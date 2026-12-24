//! Testing Sidebar View (`workbench.view.testing`), Test Results panel, inline Test Peek diff,
//! tag/filter bar, Continuous Run (watch mode), Run/Debug at Cursor, and Code Coverage Explorer
//! wired cleanly to `ExtHostTestManager`.

pub mod continuous;
pub mod coverage;
pub mod diff_peek;
pub mod filter;
pub mod results_panel;

pub use continuous::{ContinuousRunManager, ContinuousRunTrigger};
pub use coverage::{
    CoverageExplorerModel, CoverageSortOrder, CoverageTotals, CoverageTreeRow,
    EditorGutterCoverageMarker, FileCoverageDetail, LineCoverageStatus,
};
pub use diff_peek::{
    compute_line_diff, compute_word_diff, parse_test_failure_message, DiffLineKind,
    InlineDiffSpan, TestDiffLine, TestFailureDetail, TestPeekAction, TestPeekView, TestStackFrame,
};
pub use filter::{
    normalize_uri_key, uris_refer_to_same_file, ParsedTestFilter, TestFilterClause,
    TestFilterToken,
};
pub use results_panel::{
    TestResultsAction, TestResultsPanelView, TestRunHistoryEntry, TestRunItemSummary,
};

use crate::text_input::{TextInput, TextInputRenderStyle};
use parking_lot::RwLock;
use rustcode_ext_host::testing::{
    ExtHostTestManager, ExtTestControllerState, ExtTestEvent, ExtTestFileCoverage,
    ExtTestItemState, ExtTestResultRecord,
};
use rustcode_platform::accessibility::{AccessibleNode, AccessibleRole};
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, Edges, EventResult, FontMetrics, GlyphRun,
    InputEvent, KeyCode, Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Core sidebar actions matched by existing workbench callers (kept stable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestingAction {
    RunAll,
    RunController(String),
    OpenUri(String),
    SelectItem(String),
    /// "Install Additional Test Extensions..." in the empty view.
    FindTestExtensions,
}

/// Extended M7.2 testing actions consumed by `p7-wiring` (`take_extended_action()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestingExtendedAction {
    RunItem {
        controller_id: String,
        item_id: String,
    },
    DebugAll,
    DebugController(String),
    DebugItem {
        controller_id: String,
        item_id: String,
    },
    RunWithCoverage {
        controller_id: Option<String>,
        item_id: Option<String>,
    },
    CancelRun {
        controller_id: String,
        run_id: String,
    },
    ToggleGlobalContinuousRun(bool),
    ToggleControllerContinuousRun {
        controller_id: String,
        enabled: bool,
    },
    ToggleItemContinuousRun {
        controller_id: String,
        item_id: String,
        enabled: bool,
    },
    ContinuousRunTriggered(Vec<ContinuousRunTrigger>),
    ToggleExpand {
        controller_id: String,
        item_id: String,
        is_controller: bool,
        expanded: bool,
    },
    ExpandAll,
    CollapseAll,
    OpenPeek {
        test_id: String,
    },
    ClosePeek,
    OpenStackFrame(TestStackFrame),
    OpenCoverageFile(String),
    RunAtCursor {
        controller_id: String,
        item_id: String,
    },
    DebugAtCursor {
        controller_id: String,
        item_id: String,
    },
    FilterChanged(String),
    ClearResultsHistory,
    SelectRun(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestingTreeRow {
    pub controller_id: String,
    pub item_id: String,
    pub parent_item_id: Option<String>,
    pub label: String,
    pub depth: usize,
    pub is_controller: bool,
    pub has_children: bool,
    pub is_expanded: bool,
    pub uri: Option<String>,
    pub state: Option<String>,
    pub duration_ms: Option<u64>,
    pub failure_message: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub is_watched: bool,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct TestingSidebarState {
    controllers: Vec<ExtTestControllerState>,
    known_run_ids: Vec<String>,
    active_runs: Vec<(String, String)>, // (controller_id, run_id)
    results_by_controller: HashMap<String, HashMap<String, ExtTestResultRecord>>,
    coverage_by_uri: HashMap<String, ExtTestFileCoverage>,
    coverage_explorer: CoverageExplorerModel,
    results_panel: TestResultsPanelView,
    peek_view: TestPeekView,
    continuous_run: ContinuousRunManager,
    selected_item_id: Option<String>,
    collapsed_ids: HashSet<String>,
    filter_input: TextInput,
    filter_focused: bool,
    active_document_uri: Option<String>,
    coverage_section_expanded: bool,
    scroll_top: f32,
    synced_revision: u64,
    failed_count: usize,
}

#[derive(Debug, Clone)]
enum TestingRowHit {
    RunAll,
    CancelAll,
    ToggleWatchGlobal,
    ExpandAll,
    CollapseAll,
    FilterInput,
    Chevron {
        controller_id: String,
        item_id: String,
        is_controller: bool,
    },
    RunItem {
        controller_id: String,
        item_id: String,
        is_controller: bool,
    },
    DebugItem {
        controller_id: String,
        item_id: String,
        is_controller: bool,
    },
    WatchItem {
        controller_id: String,
        item_id: String,
        is_controller: bool,
    },
    CancelController(String),
    FailureDetail {
        test_id: String,
    },
    CoverageToggle,
    CoverageFile(String),
    Row {
        controller_id: String,
        item_id: String,
        uri: Option<String>,
        is_controller: bool,
    },
}

#[derive(Debug, Clone)]
struct RenderedRowLayout {
    row: TestingTreeRow,
    rect: Rect,
    indent_x: f32,
    chevron_rect: Option<Rect>,
    run_btn_rect: Option<Rect>,
    debug_btn_rect: Option<Rect>,
    watch_btn_rect: Option<Rect>,
    cancel_btn_rect: Option<Rect>,
    detail_rect: Option<Rect>,
}

#[derive(Debug, Clone)]
struct TestingLayout {
    header_rect: Rect,
    run_all_rect: Rect,
    cancel_rect: Option<Rect>,
    watch_rect: Option<Rect>,
    expand_all_rect: Option<Rect>,
    collapse_all_rect: Option<Rect>,
    filter_rect: Option<Rect>,
    body_rect: Rect,
    coverage_header_rect: Option<Rect>,
    coverage_rows: Vec<(CoverageTreeRow, Rect)>,
    rows: Vec<RenderedRowLayout>,
}

fn extract_test_message(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Object(obj) => match obj.get("message") {
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            Some(Value::Object(inner)) => inner
                .get("value")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string),
            _ => None,
        },
        _ => None,
    }
}

fn parse_item_line_range(range: &Value) -> Option<(u32, u32)> {
    let obj = range.as_object()?;
    if let (Some(start), Some(end)) = (obj.get("start"), obj.get("end")) {
        let sl = start.get("line").and_then(Value::as_u64)? as u32;
        let el = end
            .get("line")
            .and_then(Value::as_u64)
            .unwrap_or(sl as u64) as u32;
        return Some((sl, el.max(sl)));
    }
    if let Some(sl) = obj.get("startLine").and_then(Value::as_u64) {
        let sl = sl as u32;
        let el = obj
            .get("endLine")
            .and_then(Value::as_u64)
            .unwrap_or(sl as u64) as u32;
        return Some((sl, el.max(sl)));
    }
    if let Some(l) = obj.get("line").and_then(Value::as_u64) {
        let l = l as u32;
        return Some((l, l));
    }
    None
}

fn controller_collapse_key(controller_id: &str) -> String {
    format!("ctrl:{controller_id}")
}

fn item_collapse_key(controller_id: &str, item_id: &str) -> String {
    format!("item:{controller_id}:{item_id}")
}

/// Decode a `file://` URI (Windows `file:///C:/...` or POSIX `file:///...`) or local path.
pub fn decode_test_uri_to_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(rustcode_platform::file_uri_to_path(trimmed))
}

pub struct TestingSidebarView {
    state: RwLock<TestingSidebarState>,
    pub last_action: Option<TestingAction>,
    pub last_extended_action: Option<TestingExtendedAction>,
    pub localizer: Localizer,
    last_font: RwLock<FontMetrics>,
}

impl Default for TestingSidebarView {
    fn default() -> Self {
        Self::new()
    }
}

/// Shown in a workspace without tests.
const NO_TESTS_MESSAGE: &str = "No tests have been found in this workspace yet.";

impl TestingSidebarView {
    pub fn new() -> Self {
        let st = TestingSidebarState {
            coverage_section_expanded: true,
            ..TestingSidebarState::default()
        };
        Self {
            state: RwLock::new(st),
            last_action: None,
            last_extended_action: None,
            localizer: Localizer::default(),
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    pub fn take_extended_action(&mut self) -> Option<TestingExtendedAction> {
        self.last_extended_action.take()
    }

    pub fn failed_count(&self) -> usize {
        self.state.read().failed_count
    }

    pub fn selected_item_id(&self) -> Option<String> {
        self.state.read().selected_item_id.clone()
    }

    pub fn set_selected_item_id(&self, id: Option<String>) {
        self.state.write().selected_item_id = id;
    }

    // ── Expand / Collapse & Persistent State ──────────────────────────────────

    pub fn toggle_expand_controller(&mut self, controller_id: &str) -> bool {
        let key = controller_collapse_key(controller_id);
        let expanded = {
            let mut guard = self.state.write();
            if guard.collapsed_ids.remove(&key) {
                true
            } else {
                guard.collapsed_ids.insert(key);
                false
            }
        };
        self.last_extended_action = Some(TestingExtendedAction::ToggleExpand {
            controller_id: controller_id.to_string(),
            item_id: controller_id.to_string(),
            is_controller: true,
            expanded,
        });
        expanded
    }

    pub fn toggle_expand_item(&mut self, controller_id: &str, item_id: &str) -> bool {
        let key = item_collapse_key(controller_id, item_id);
        let expanded = {
            let mut guard = self.state.write();
            if guard.collapsed_ids.remove(&key) {
                true
            } else {
                guard.collapsed_ids.insert(key);
                false
            }
        };
        self.last_extended_action = Some(TestingExtendedAction::ToggleExpand {
            controller_id: controller_id.to_string(),
            item_id: item_id.to_string(),
            is_controller: false,
            expanded,
        });
        expanded
    }

    pub fn expand_all(&mut self) {
        self.state.write().collapsed_ids.clear();
        self.last_extended_action = Some(TestingExtendedAction::ExpandAll);
    }

    pub fn collapse_all(&mut self) {
        {
            let mut guard = self.state.write();
            let mut keys = HashSet::new();
            for ctrl in &guard.controllers {
                if !ctrl.items.is_empty() {
                    keys.insert(controller_collapse_key(&ctrl.id));
                }
                let mut stack: Vec<&ExtTestItemState> = ctrl.items.iter().collect();
                while let Some(item) = stack.pop() {
                    if !item.children.is_empty() {
                        keys.insert(item_collapse_key(&ctrl.id, &item.id));
                        for c in &item.children {
                            stack.push(c);
                        }
                    }
                }
            }
            guard.collapsed_ids = keys;
        }
        self.last_extended_action = Some(TestingExtendedAction::CollapseAll);
    }

    /// Exports persistent collapsed node keys (`ctrl:<id>`, `item:<ctrl>:<id>`).
    pub fn collapsed_state_snapshot(&self) -> HashSet<String> {
        self.state.read().collapsed_ids.clone()
    }

    /// Restores persistent collapsed node keys across reloads/sessions.
    pub fn restore_collapsed_state(&self, collapsed_ids: HashSet<String>) {
        self.state.write().collapsed_ids = collapsed_ids;
    }

    // ── Filter Bar & Tags ─────────────────────────────────────────────────────

    pub fn filter_query(&self) -> String {
        self.state.read().filter_input.text.clone()
    }

    pub fn set_filter_query(&mut self, query: impl Into<String>) {
        let q = query.into();
        self.state.write().filter_input.set_text(q.clone());
        self.last_extended_action = Some(TestingExtendedAction::FilterChanged(q));
    }

    pub fn set_active_document_uri(&self, uri: Option<String>) {
        self.state.write().active_document_uri = uri;
    }

    // ── Per-Test Run / Debug / Cancel / Continuous Run ────────────────────────

    pub fn trigger_run_item(&mut self, controller_id: &str, item_id: &str) {
        self.last_extended_action = Some(TestingExtendedAction::RunItem {
            controller_id: controller_id.to_string(),
            item_id: item_id.to_string(),
        });
    }

    pub fn trigger_debug_item(&mut self, controller_id: &str, item_id: &str) {
        self.last_extended_action = Some(TestingExtendedAction::DebugItem {
            controller_id: controller_id.to_string(),
            item_id: item_id.to_string(),
        });
    }

    pub fn trigger_run_with_coverage(
        &mut self,
        controller_id: Option<String>,
        item_id: Option<String>,
    ) {
        self.last_extended_action = Some(TestingExtendedAction::RunWithCoverage {
            controller_id,
            item_id,
        });
    }

    pub fn trigger_cancel_run(&mut self, controller_id: &str, run_id: &str) {
        self.last_extended_action = Some(TestingExtendedAction::CancelRun {
            controller_id: controller_id.to_string(),
            run_id: run_id.to_string(),
        });
    }

    pub fn toggle_global_continuous_run(&mut self) -> bool {
        let enabled = self.state.write().continuous_run.toggle_global();
        self.last_extended_action = Some(TestingExtendedAction::ToggleGlobalContinuousRun(enabled));
        enabled
    }

    pub fn is_global_continuous_run_enabled(&self) -> bool {
        self.state.read().continuous_run.global_enabled
    }

    pub fn toggle_item_continuous_run(&mut self, controller_id: &str, item_id: &str) -> bool {
        let enabled = self
            .state
            .write()
            .continuous_run
            .toggle_item(controller_id, item_id);
        self.last_extended_action = Some(TestingExtendedAction::ToggleItemContinuousRun {
            controller_id: controller_id.to_string(),
            item_id: item_id.to_string(),
            enabled,
        });
        enabled
    }

    /// Notify Continuous Run watch mode that `saved_uri` was saved; enqueues and returns
    /// matching `ContinuousRunTrigger` items.
    pub fn on_file_saved(&mut self, saved_uri: &str) -> Vec<ContinuousRunTrigger> {
        let triggers = {
            let mut guard = self.state.write();
            let controllers = guard.controllers.clone();
            guard.continuous_run.on_file_saved(saved_uri, &controllers)
        };
        if !triggers.is_empty() {
            self.last_extended_action =
                Some(TestingExtendedAction::ContinuousRunTriggered(triggers.clone()));
        }
        triggers
    }

    pub fn take_continuous_run_triggers(&self) -> Vec<ContinuousRunTrigger> {
        self.state.write().continuous_run.take_pending_triggers()
    }

    // ── Run / Debug at Cursor ─────────────────────────────────────────────────

    /// Finds the innermost enclosing `TestItem` `(controller_id, item_id)` matching `uri` and
    /// 0-based `line_0based` (smallest line span wins; deeper tree depth breaks ties).
    pub fn find_test_at_cursor(&self, uri: &str, line_0based: u32) -> Option<(String, String)> {
        let guard = self.state.read();
        let mut best: Option<(u32, usize, String, String)> = None; // (span, depth, ctrl_id, item_id)

        for ctrl in &guard.controllers {
            if ctrl.is_disposed {
                continue;
            }
            let mut stack: Vec<(&ExtTestItemState, usize)> =
                ctrl.items.iter().map(|i| (i, 1)).collect();
            while let Some((item, depth)) = stack.pop() {
                if let (Some(item_uri), Some(range_val)) =
                    (item.uri.as_deref(), item.range.as_ref())
                {
                    if uris_refer_to_same_file(item_uri, uri) {
                        if let Some((start_l, end_l)) = parse_item_line_range(range_val) {
                            if line_0based >= start_l && line_0based <= end_l {
                                let span = end_l.saturating_sub(start_l);
                                let replace = match &best {
                                    None => true,
                                    Some((b_span, b_depth, _, _)) => {
                                        span < *b_span || (span == *b_span && depth > *b_depth)
                                    }
                                };
                                if replace {
                                    best = Some((span, depth, ctrl.id.clone(), item.id.clone()));
                                }
                            }
                        }
                    }
                }
                for child in &item.children {
                    stack.push((child, depth + 1));
                }
            }
        }

        best.map(|(_, _, cid, iid)| (cid, iid))
    }

    pub fn run_at_cursor(
        &mut self,
        uri: &str,
        line_0based: u32,
    ) -> Option<TestingExtendedAction> {
        let (controller_id, item_id) = self.find_test_at_cursor(uri, line_0based)?;
        let act = TestingExtendedAction::RunAtCursor {
            controller_id,
            item_id,
        };
        self.last_extended_action = Some(act.clone());
        Some(act)
    }

    pub fn debug_at_cursor(
        &mut self,
        uri: &str,
        line_0based: u32,
    ) -> Option<TestingExtendedAction> {
        let (controller_id, item_id) = self.find_test_at_cursor(uri, line_0based)?;
        let act = TestingExtendedAction::DebugAtCursor {
            controller_id,
            item_id,
        };
        self.last_extended_action = Some(act.clone());
        Some(act)
    }

    // ── Results Panel, Peek Diff & Coverage Accessors ─────────────────────────

    pub fn run_history(&self) -> Vec<TestRunHistoryEntry> {
        self.state.read().results_panel.runs.clone()
    }

    pub fn active_run_history(&self) -> Option<TestRunHistoryEntry> {
        self.state.read().results_panel.active_run().cloned()
    }

    pub fn select_run_history(&mut self, run_id: &str) -> bool {
        let ok = self.state.write().results_panel.select_run(run_id);
        if ok {
            self.last_extended_action = Some(TestingExtendedAction::SelectRun(run_id.to_string()));
        }
        ok
    }

    pub fn clear_results_history(&mut self, include_active: bool) {
        self.state
            .write()
            .results_panel
            .clear_history(include_active);
        self.last_extended_action = Some(TestingExtendedAction::ClearResultsHistory);
    }

    pub fn render_results_panel(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        self.state
            .read()
            .results_panel
            .render(bounds, theme, font, scene);
    }

    pub fn handle_results_panel_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let (res, act) = {
            let mut guard = self.state.write();
            let res = guard.results_panel.handle_event(event, bounds);
            let act = guard.results_panel.last_action.take();
            (res, act)
        };
        if let Some(a) = act {
            match a {
                TestResultsAction::SelectRun(rid) => {
                    self.last_extended_action = Some(TestingExtendedAction::SelectRun(rid));
                }
                TestResultsAction::ClearHistory => {
                    self.last_extended_action = Some(TestingExtendedAction::ClearResultsHistory);
                }
                TestResultsAction::CancelRun {
                    controller_id,
                    run_id,
                } => {
                    self.last_extended_action = Some(TestingExtendedAction::CancelRun {
                        controller_id,
                        run_id,
                    });
                }
                TestResultsAction::OpenTestPeek(test_id) => {
                    self.open_peek_for_test(&test_id);
                }
                TestResultsAction::OpenStackFrame(frame) => {
                    self.last_extended_action =
                        Some(TestingExtendedAction::OpenStackFrame(frame));
                }
            }
        }
        res
    }

    pub fn open_peek_for_test(&mut self, test_id: &str) -> bool {
        let ok = self.state.write().peek_view.open_for_test(test_id);
        if ok {
            self.last_extended_action = Some(TestingExtendedAction::OpenPeek {
                test_id: test_id.to_string(),
            });
        }
        ok
    }

    pub fn close_peek(&mut self) {
        self.state.write().peek_view.close();
        self.last_extended_action = Some(TestingExtendedAction::ClosePeek);
    }

    pub fn is_peek_open(&self) -> bool {
        self.state.read().peek_view.open
    }

    pub fn current_peek_failure(&self) -> Option<TestFailureDetail> {
        self.state.read().peek_view.current().cloned()
    }

    pub fn current_peek_diff(&self) -> Vec<TestDiffLine> {
        self.state.read().peek_view.current_diff_lines()
    }

    pub fn peek_next_failure(&self) -> Option<TestFailureDetail> {
        self.state.write().peek_view.next_failure().cloned()
    }

    pub fn peek_prev_failure(&self) -> Option<TestFailureDetail> {
        self.state.write().peek_view.prev_failure().cloned()
    }

    pub fn render_peek(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        self.state
            .read()
            .peek_view
            .render(bounds, theme, font, scene);
    }

    pub fn handle_peek_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let (res, act) = {
            let mut guard = self.state.write();
            let res = guard.peek_view.handle_event(event, bounds);
            let act = guard.peek_view.last_action.take();
            (res, act)
        };
        if let Some(a) = act {
            match a {
                TestPeekAction::Close => {
                    self.last_extended_action = Some(TestingExtendedAction::ClosePeek);
                }
                TestPeekAction::OpenStackFrame(frame) => {
                    self.last_extended_action =
                        Some(TestingExtendedAction::OpenStackFrame(frame));
                }
                TestPeekAction::NextFailure(_) | TestPeekAction::PrevFailure(_) => {
                    if let Some(cur) = self.current_peek_failure() {
                        self.last_extended_action = Some(TestingExtendedAction::OpenPeek {
                            test_id: cur.test_id,
                        });
                    }
                }
            }
        }
        res
    }

    pub fn file_coverage(&self) -> Vec<ExtTestFileCoverage> {
        let mut out: Vec<ExtTestFileCoverage> = self
            .state
            .read()
            .coverage_by_uri
            .values()
            .cloned()
            .collect();
        out.sort_by(|a, b| a.uri.cmp(&b.uri));
        out
    }

    /// Returns `(covered_statements, total_statements)` aggregated across synced file coverage.
    pub fn coverage_summary(&self) -> (u32, u32) {
        self.state
            .read()
            .coverage_by_uri
            .values()
            .fold((0, 0), |(c, t), f| {
                let (sc, st) = f
                    .statement_coverage
                    .as_ref()
                    .map(|cov| (cov.covered, cov.total))
                    .unwrap_or((0, 0));
                (c.saturating_add(sc), t.saturating_add(st))
            })
    }

    pub fn coverage_totals(&self) -> CoverageTotals {
        self.state.read().coverage_explorer.overall_totals()
    }

    pub fn coverage_tree_rows(&self) -> Vec<CoverageTreeRow> {
        self.state.read().coverage_explorer.tree_rows()
    }

    pub fn set_coverage_sort_order(&self, order: CoverageSortOrder) {
        self.state.write().coverage_explorer.set_sort_order(order);
    }

    /// Returns green/red/partial gutter coverage markers for `uri`, ready for editor rendering.
    pub fn gutter_coverage_for_uri(&self, uri: &str) -> Vec<EditorGutterCoverageMarker> {
        self.state
            .read()
            .coverage_explorer
            .gutter_markers_for_uri(uri)
    }

    /// Synchronize active controllers, run outputs (`RunOutputAppended`), failure peek details,
    /// and detailed file coverage from `ExtHostTestManager`.
    /// Returns the total count of currently failed/errored tests across non-disposed controllers.
    pub fn sync_from_manager(&self, mgr: &ExtHostTestManager) -> usize {
        let rev = mgr.revision();
        {
            let guard = self.state.read();
            if guard.synced_revision == rev {
                return guard.failed_count;
            }
        }

        let events = mgr.take_pending_events();
        let mut guard = self.state.write();

        for ev in events {
            match ev {
                ExtTestEvent::RunOutputAppended { run_id, output } => {
                    if !guard.known_run_ids.contains(&run_id) {
                        guard.known_run_ids.push(run_id.clone());
                    }
                    guard.results_panel.append_run_output(&run_id, &output);
                }
                ExtTestEvent::RunCreated { run_id, .. }
                | ExtTestEvent::TestStateUpdated { run_id, .. }
                | ExtTestEvent::CoverageAdded { run_id, .. }
                | ExtTestEvent::DetailedCoverageLoaded { run_id, .. }
                | ExtTestEvent::RunCancelled { run_id }
                | ExtTestEvent::RunEnded { run_id } => {
                    if !guard.known_run_ids.contains(&run_id) {
                        guard.known_run_ids.push(run_id);
                    }
                }
                ExtTestEvent::ItemPatched { .. } => {}
                ExtTestEvent::ResultsInvalidated { controller_id } => {
                    guard.results_by_controller.remove(&controller_id);
                    guard.coverage_by_uri.clear();
                    guard.coverage_explorer.clear();
                    guard.results_panel.invalidate_controller(&controller_id);
                    guard.known_run_ids.retain(|rid| {
                        mgr.get_run(rid)
                            .is_some_and(|r| r.controller_id != controller_id)
                    });
                }
                _ => {}
            }
        }

        let mut controllers: Vec<ExtTestControllerState> = mgr
            .list_controllers()
            .into_iter()
            .filter(|c| !c.is_disposed)
            .collect();
        controllers.sort_by(|a, b| {
            a.label
                .to_ascii_lowercase()
                .cmp(&b.label.to_ascii_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut item_labels: HashMap<String, (String, Option<String>)> = HashMap::new();
        for ctrl in &controllers {
            let mut stack: Vec<&ExtTestItemState> = ctrl.items.iter().collect();
            while let Some(item) = stack.pop() {
                item_labels.insert(item.id.clone(), (item.label.clone(), item.uri.clone()));
                for ch in &item.children {
                    stack.push(ch);
                }
            }
        }

        let active_ctrl_ids: HashSet<String> = controllers.iter().map(|c| c.id.clone()).collect();
        let mut results_by_ctrl: HashMap<String, HashMap<String, ExtTestResultRecord>> =
            HashMap::new();
        let mut coverage_by_uri: HashMap<String, ExtTestFileCoverage> = HashMap::new();
        let mut active_runs: Vec<(String, String)> = Vec::new();
        let mut cov_explorer = CoverageExplorerModel::with_options(
            guard.coverage_explorer.sort_order,
            guard.coverage_explorer.visible,
        );

        let run_ids = guard.known_run_ids.clone();
        for run_id in run_ids {
            if let Some(run) = mgr.get_run(&run_id) {
                if !active_ctrl_ids.contains(&run.controller_id) {
                    continue;
                }
                let is_cancelled = mgr.is_run_cancelled(&run.run_id);
                guard
                    .results_panel
                    .upsert_from_run_state(&run, is_cancelled, &item_labels);
                if !run.is_ended && !is_cancelled {
                    active_runs.push((run.controller_id.clone(), run.run_id.clone()));
                }
                let entry = results_by_ctrl.entry(run.controller_id.clone()).or_default();
                for (test_id, record) in run.results {
                    entry.insert(test_id, record);
                }
                for cov in run.coverage {
                    let det = mgr.get_detailed_coverage(&run.run_id, &cov.uri);
                    cov_explorer.upsert(&cov, det.as_ref());
                    coverage_by_uri.insert(cov.uri.clone(), cov);
                }
            }
        }

        // Compute failed count and gather structured failure details for TestPeekView
        let mut failed_count = 0usize;
        let mut failures: Vec<TestFailureDetail> = Vec::new();
        for ctrl in &controllers {
            let Some(ctrl_results) = results_by_ctrl.get(&ctrl.id) else {
                continue;
            };
            let mut seen_ids = HashSet::new();
            let mut stack: Vec<&ExtTestItemState> = ctrl.items.iter().rev().collect();
            while let Some(item) = stack.pop() {
                if seen_ids.insert(item.id.as_str()) {
                    if let Some(rec) = ctrl_results.get(&item.id) {
                        if rec.state == "failed" || rec.state == "errored" {
                            failed_count += 1;
                            let mut pushed = false;
                            for msg in &rec.messages {
                                if let Some(detail) = parse_test_failure_message(
                                    &ctrl.id,
                                    &item.id,
                                    &item.label,
                                    item.uri.as_deref(),
                                    msg,
                                ) {
                                    failures.push(detail);
                                    pushed = true;
                                }
                            }
                            if !pushed {
                                failures.push(TestFailureDetail {
                                    controller_id: ctrl.id.clone(),
                                    test_id: item.id.clone(),
                                    test_label: item.label.clone(),
                                    uri: item.uri.clone(),
                                    line: item
                                        .range
                                        .as_ref()
                                        .and_then(parse_item_line_range)
                                        .map(|(s, _)| s + 1),
                                    message: format!("Test '{}' {}", item.label, rec.state),
                                    expected: None,
                                    actual: None,
                                    stack_frames: Vec::new(),
                                });
                            }
                        }
                    }
                }
                for child in item.children.iter().rev() {
                    stack.push(child);
                }
            }
        }

        guard.controllers = controllers;
        guard.active_runs = active_runs;
        guard.results_by_controller = results_by_ctrl;
        guard.coverage_by_uri = coverage_by_uri;
        guard.coverage_explorer = cov_explorer;
        guard.peek_view.set_failures(failures);
        guard.failed_count = failed_count;
        guard.synced_revision = rev;
        failed_count
    }

    /// Flatten active controllers and their test hierarchies iteratively (stack-safe for deep
    /// trees), applying the active tag/filter bar query with ancestor preservation.
    pub fn flattened_rows(&self) -> Vec<TestingTreeRow> {
        let guard = self.state.read();
        let filter = ParsedTestFilter::parse(&guard.filter_input.text);
        let active_doc = guard.active_document_uri.as_deref();
        let mut rows = Vec::new();

        for ctrl in &guard.controllers {
            if ctrl.is_disposed {
                continue;
            }
            let ctrl_results = guard.results_by_controller.get(&ctrl.id);
            if !filter.is_empty()
                && !ctrl
                    .items
                    .iter()
                    .any(|it| filter.matches_subtree(it, ctrl_results, active_doc))
            {
                continue;
            }
            let ctrl_collapsed =
                filter.is_empty() && guard.collapsed_ids.contains(&controller_collapse_key(&ctrl.id));
            rows.push(TestingTreeRow {
                controller_id: ctrl.id.clone(),
                item_id: ctrl.id.clone(),
                parent_item_id: None,
                label: ctrl.label.clone(),
                depth: 0,
                is_controller: true,
                has_children: !ctrl.items.is_empty(),
                is_expanded: !ctrl_collapsed,
                uri: None,
                state: if guard.active_runs.iter().any(|(cid, _)| cid == &ctrl.id) {
                    Some("running".to_string())
                } else {
                    None
                },
                duration_ms: None,
                failure_message: None,
                description: None,
                tags: Vec::new(),
                is_watched: guard.continuous_run.is_controller_watched(&ctrl.id),
                busy: false,
                error: None,
            });
            if ctrl_collapsed {
                continue;
            }

            let mut stack: Vec<(&ExtTestItemState, usize, String)> = Vec::new();
            for item in ctrl.items.iter().rev() {
                stack.push((item, 1, ctrl.id.clone()));
            }
            while let Some((item, depth, parent_id)) = stack.pop() {
                if !filter.is_empty() && !filter.matches_subtree(item, ctrl_results, active_doc) {
                    continue;
                }
                let rec = ctrl_results.and_then(|m| m.get(&item.id));
                let state = rec.map(|r| r.state.clone());
                let duration_ms = rec.and_then(|r| r.duration);
                let failure_message =
                    rec.and_then(|r| r.messages.iter().find_map(extract_test_message));
                let item_key = item_collapse_key(&ctrl.id, &item.id);
                let collapsed = filter.is_empty() && guard.collapsed_ids.contains(&item_key);
                let item_error = item.error.as_ref().and_then(extract_test_message);
                rows.push(TestingTreeRow {
                    controller_id: ctrl.id.clone(),
                    item_id: item.id.clone(),
                    parent_item_id: Some(parent_id),
                    label: item.label.clone(),
                    depth,
                    is_controller: false,
                    has_children: !item.children.is_empty() || item.can_resolve_children,
                    is_expanded: !collapsed,
                    uri: item.uri.clone(),
                    state: if item.busy && state.is_none() {
                        Some("running".to_string())
                    } else {
                        state
                    },
                    duration_ms,
                    failure_message: failure_message.or_else(|| item_error.clone()),
                    description: item.description.clone(),
                    tags: item.tags.clone(),
                    is_watched: guard.continuous_run.is_item_watched(&ctrl.id, &item.id),
                    busy: item.busy,
                    error: item_error,
                });
                if !collapsed {
                    for child in item.children.iter().rev() {
                        stack.push((child, depth + 1, item.id.clone()));
                    }
                }
            }
        }
        rows
    }

    fn filter_text_is_empty(&self) -> bool {
        self.state.read().filter_input.text.trim().is_empty()
    }

    /// The "Install Additional Test Extensions..." button of the empty view.
    fn welcome_button_rect(body: Rect, font: &FontMetrics) -> Rect {
        let pad = 20.0f32.min(body.width() * 0.1);
        Rect::from_xywh(
            body.min_x() + pad,
            body.min_y() + 12.0 + font.line_height * 2.0 + 10.0,
            (body.width() - pad * 2.0).max(0.0),
            28.0,
        )
        .clamp_to_bounds(body)
    }

    /// VS Code's welcome content for a workspace without tests.
    fn render_welcome(
        &self,
        layout: &TestingLayout,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let button = Self::welcome_button_rect(layout.body_rect, font);
        let text = self.localizer.t(
            "testing.noTests",
            NO_TESTS_MESSAGE,
        );
        let lines = crate::section::wrap_words(&text, button.width(), font, font.font_size);
        for (idx, line) in lines.into_iter().take(2).enumerate() {
            let y = layout.body_rect.min_y() + 12.0 + idx as f32 * font.line_height;
            let line_rect = Rect::from_xywh(button.min_x(), y, button.width(), font.line_height)
                .clamp_to_bounds(layout.body_rect);
            scene.push_finite_text(
                GlyphRun::new(
                    line,
                    Point::new(button.min_x(), y),
                    line_rect,
                    theme.sidebar_fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
        }
        if button.height() > 20.0 {
            crate::section::push_welcome_button(
                scene,
                button,
                "Install Additional Test Extensions...",
                theme,
                font,
            );
        }
    }

    fn compute_layout(&self, bounds: Rect, font: &FontMetrics) -> TestingLayout {
        let header_h = 28.0f32.min(bounds.height().max(0.0));
        let header_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h)
                .clamp_to_bounds(bounds);

        let _ = font;
        let run_w = 20.0f32.min((bounds.width() * 0.42).max(0.0));
        let run_h = 20.0f32.min(header_h);
        let btn_y = header_rect.min_y() + ((header_h - run_h) * 0.5).max(0.0);
        let run_all_rect = Rect::from_xywh(
            (header_rect.max_x() - run_w - 6.0).max(header_rect.min_x()),
            btn_y,
            run_w,
            run_h,
        )
        .clamp_to_bounds(header_rect);

        let (has_active_run, has_cov, cov_expanded, scroll_top) = {
            let g = self.state.read();
            (
                !g.active_runs.is_empty(),
                !g.coverage_explorer.is_empty(),
                g.coverage_section_expanded,
                g.scroll_top,
            )
        };

        let icon_w = 20.0f32;
        let mut cursor_x = run_all_rect.min_x() - 3.0;
        let min_title_space = header_rect.min_x() + 68.0;
        let mut alloc_header_icon = || -> Option<Rect> {
            if cursor_x - icon_w >= min_title_space {
                cursor_x -= icon_w;
                let r = Rect::from_xywh(cursor_x, btn_y, icon_w, run_h).clamp_to_bounds(header_rect);
                cursor_x -= 2.0;
                Some(r)
            } else {
                None
            }
        };
        let cancel_rect = if has_active_run {
            alloc_header_icon()
        } else {
            None
        };
        let watch_rect = alloc_header_icon();
        let collapse_all_rect = alloc_header_icon();
        let expand_all_rect = alloc_header_icon();

        // Nothing to filter in a workspace without tests: the welcome text starts at the top.
        let has_filter = !self.state.read().controllers.is_empty() || !self.filter_text_is_empty();
        let filter_h = if has_filter && bounds.height() >= 110.0 && bounds.width() >= 140.0 {
            24.0
        } else {
            0.0
        };
        let filter_rect = if filter_h > 0.0 {
            Some(
                Rect::from_xywh(
                    bounds.min_x() + 6.0,
                    header_rect.max_y() + 2.0,
                    (bounds.width() - 12.0).max(0.0),
                    filter_h - 4.0,
                )
                .clamp_to_bounds(bounds),
            )
        } else {
            None
        };

        let body_top = header_rect.max_y() + filter_h;
        let avail_body_h = (bounds.max_y() - body_top).max(0.0);

        let cov_tree = if has_cov {
            self.coverage_tree_rows()
        } else {
            Vec::new()
        };
        let cov_row_h = 20.0f32;
        let cov_section_h = if has_cov && avail_body_h >= 120.0 {
            if cov_expanded {
                (22.0 + (cov_tree.len().min(5) as f32) * cov_row_h).min(avail_body_h * 0.4)
            } else {
                22.0
            }
        } else {
            0.0
        };

        let body_rect = Rect::from_xywh(
            bounds.min_x(),
            body_top,
            bounds.width(),
            (avail_body_h - cov_section_h).max(0.0),
        )
        .clamp_to_bounds(bounds);

        let mut coverage_header_rect = None;
        let mut coverage_rows = Vec::new();
        if cov_section_h > 0.0 {
            let ch = Rect::from_xywh(
                bounds.min_x(),
                body_rect.max_y(),
                bounds.width(),
                22.0f32.min(cov_section_h),
            )
            .clamp_to_bounds(bounds);
            coverage_header_rect = Some(ch);
            if cov_expanded {
                let mut cy = ch.max_y();
                for crow in cov_tree {
                    if cy + cov_row_h > bounds.max_y() + 0.5 {
                        break;
                    }
                    let cr = Rect::from_xywh(
                        bounds.min_x(),
                        cy,
                        bounds.width(),
                        cov_row_h.min((bounds.max_y() - cy).max(0.0)),
                    )
                    .clamp_to_bounds(bounds);
                    coverage_rows.push((crow, cr));
                    cy += cov_row_h;
                }
            }
        }

        let rows_data = self.flattened_rows();
        let base_row_h = (font.line_height + 6.0).max(22.0);
        let detail_h = (font.line_height + 2.0).max(16.0);
        let show_row_actions = body_rect.width() >= 200.0;

        let mut layout_rows = Vec::with_capacity(rows_data.len());
        let mut cur_y = body_rect.min_y() - scroll_top;

        for row in rows_data {
            let has_detail = row.failure_message.is_some();
            let total_h = base_row_h + if has_detail { detail_h } else { 0.0 };
            if cur_y + total_h <= body_rect.min_y() {
                cur_y += total_h;
                continue;
            }
            if cur_y >= body_rect.max_y() {
                break;
            }

            let max_indent = (body_rect.width() - 72.0).max(0.0);
            let indent = (8.0 + row.depth as f32 * 12.0).min(max_indent);
            let row_rect = Rect::from_xywh(
                body_rect.min_x(),
                cur_y,
                body_rect.width(),
                base_row_h.min((body_rect.max_y() - cur_y).max(0.0)),
            )
            .clamp_to_bounds(body_rect);

            let indent_x = (body_rect.min_x() + indent).min(body_rect.max_x());
            let chevron_rect = if row.has_children && row_rect.width() > 24.0 {
                Some(
                    Rect::from_xywh(indent_x, row_rect.min_y(), 14.0, row_rect.height())
                        .clamp_to_bounds(row_rect),
                )
            } else {
                None
            };

            let (run_btn_rect, debug_btn_rect, watch_btn_rect, cancel_btn_rect) =
                if show_row_actions && row_rect.height() >= 14.0 {
                    let bw = 16.0;
                    let bh = (row_rect.height() - 4.0).max(10.0);
                    let by = row_rect.min_y() + 2.0;
                    let is_running = row.state.as_deref() == Some("running");
                    let wx = row_rect.max_x() - 4.0 - bw;
                    let dx = wx - 2.0 - bw;
                    let rx = dx - 2.0 - bw;
                    let w_r = Rect::from_xywh(wx, by, bw, bh).clamp_to_bounds(row_rect);
                    let d_r = Rect::from_xywh(dx, by, bw, bh).clamp_to_bounds(row_rect);
                    let r_r = Rect::from_xywh(rx, by, bw, bh).clamp_to_bounds(row_rect);
                    if is_running && row.is_controller {
                        (None, Some(d_r), Some(w_r), Some(r_r))
                    } else {
                        (Some(r_r), Some(d_r), Some(w_r), None)
                    }
                } else {
                    (None, None, None, None)
                };

            let detail_rect = if has_detail && cur_y + base_row_h < body_rect.max_y() {
                Some(
                    Rect::from_xywh(
                        body_rect.min_x(),
                        cur_y + base_row_h,
                        body_rect.width(),
                        detail_h.min((body_rect.max_y() - (cur_y + base_row_h)).max(0.0)),
                    )
                    .clamp_to_bounds(body_rect),
                )
            } else {
                None
            };

            layout_rows.push(RenderedRowLayout {
                row,
                rect: row_rect,
                indent_x,
                chevron_rect,
                run_btn_rect,
                debug_btn_rect,
                watch_btn_rect,
                cancel_btn_rect,
                detail_rect,
            });
            cur_y += total_h;
        }

        TestingLayout {
            header_rect,
            run_all_rect,
            cancel_rect,
            watch_rect,
            expand_all_rect,
            collapse_all_rect,
            filter_rect,
            body_rect,
            coverage_header_rect,
            coverage_rows,
            rows: layout_rows,
        }
    }

    pub fn accessibility_nodes(&self, bounds: Rect, font: &FontMetrics) -> Vec<AccessibleNode> {
        let layout = self.compute_layout(bounds, font);
        let selected_id = self.selected_item_id();

        let run_btn = AccessibleNode::new(
            "testing.runAll",
            AccessibleRole::Button,
            "Run All",
            layout.run_all_rect,
        )
        .with_action("press");

        let mut tree = AccessibleNode::new(
            "workbench.sidebar.testing.tree",
            AccessibleRole::Tree,
            "Testing",
            layout.body_rect,
        );

        if layout.rows.is_empty() {
            tree.add_child(AccessibleNode::new(
                "testing.empty",
                AccessibleRole::StaticText,
                NO_TESTS_MESSAGE,
                layout.body_rect,
            ));
        } else {
            for item_layout in &layout.rows {
                let row = &item_layout.row;
                let mut desc_parts = Vec::new();
                if let Some(st) = &row.state {
                    desc_parts.push(st.clone());
                }
                if let Some(ms) = row.duration_ms {
                    desc_parts.push(format!("{}ms", ms));
                }
                if !row.tags.is_empty() {
                    desc_parts.push(
                        row.tags
                            .iter()
                            .map(|t| format!("@{t}"))
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
                if let Some(msg) = &row.failure_message {
                    desc_parts.push(msg.clone());
                }
                let mut node = AccessibleNode::new(
                    format!("testing.item.{}.{}", row.controller_id, row.item_id),
                    AccessibleRole::TreeItem,
                    row.label.clone(),
                    item_layout.rect,
                )
                .with_selected(selected_id.as_deref() == Some(row.item_id.as_str()));
                if row.has_children {
                    node = node.with_expanded(row.is_expanded);
                }
                if !desc_parts.is_empty() {
                    node = node.with_description(desc_parts.join(" "));
                }
                tree.add_child(node);
            }
        }

        vec![run_btn, tree]
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_small_icon_btn(
    scene: &mut Scene,
    rect: Rect,
    bounds: Rect,
    label: &str,
    bg: Option<Rgba>,
    fg: Rgba,
    font: &FontMetrics,
    font_size: f32,
) {
    let clamped = rect.clamp_to_bounds(bounds);
    if clamped.width() <= 2.0 || clamped.height() <= 2.0 {
        return;
    }
    if let Some(bg) = bg {
        scene.push_finite_quad(Quad::new(clamped).with_background(bg).with_corner_radius(3.0));
    }
    let w = measure_label_width(label, font, font_size);
    let x = clamped.min_x() + ((clamped.width() - w) * 0.5).max(0.0);
    let y = clamped.min_y() + ((clamped.height() - font.line_height) * 0.5).max(0.0);
    let _ = push_label_glyph_runs(
        scene,
        label,
        Point::new(x, y),
        clamped,
        font,
        font_size,
        fg,
        false,
        false,
        false,
    );
}

impl View for TestingSidebarView {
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
        *self.last_font.write() = font.clone();

        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        let layout = self.compute_layout(bounds, font);
        let selected_id = self.selected_item_id();
        let watch_global = self.is_global_continuous_run_enabled();

        // Header ("TESTING" + toolbar icons + "Run All")
        if layout.header_rect.height() > 0.0 && layout.header_rect.width() > 0.0 {
            let left_btn_x = layout
                .expand_all_rect
                .or(layout.collapse_all_rect)
                .or(layout.watch_rect)
                .or(layout.cancel_rect)
                .map(|r| r.min_x())
                .unwrap_or(layout.run_all_rect.min_x());
            let title_x = (layout.header_rect.min_x() + 12.0).min(layout.header_rect.max_x());
            let title_y = layout.header_rect.min_y()
                + ((layout.header_rect.height() - font.line_height) * 0.5).max(0.0);
            let title_w = (left_btn_x - title_x - 4.0).max(0.0);
            if title_w > 0.0 {
                let tr = Rect::from_xywh(
                    title_x,
                    title_y,
                    title_w,
                    font.line_height.min(layout.header_rect.height()),
                )
                .clamp_to_bounds(layout.header_rect);
                scene.push_finite_text(
                    GlyphRun::new(
                        self.localizer.t("testing.title", "Testing"),
                        Point::new(title_x, title_y),
                        tr,
                        theme.sidebar_header_fg,
                        theme.modern.title_size(font.font_size),
                    )
                    .with_font_metrics(font)
                    .with_style(theme.modern.enabled, false, false),
                );
            }

            let hdr_icon_sz = (font.font_size * 0.95).max(11.0);
            if let Some(r) = layout.expand_all_rect {
                draw_small_icon_btn(
                    scene,
                    r,
                    bounds,
                    "$(expand-all)",
                    None,
                    theme.sidebar_header_fg,
                    font,
                    hdr_icon_sz,
                );
            }
            if let Some(r) = layout.collapse_all_rect {
                draw_small_icon_btn(
                    scene,
                    r,
                    bounds,
                    "$(collapse-all)",
                    None,
                    theme.sidebar_header_fg,
                    font,
                    hdr_icon_sz,
                );
            }
            if let Some(r) = layout.watch_rect {
                draw_small_icon_btn(
                    scene,
                    r,
                    bounds,
                    "$(eye)",
                    watch_global.then_some(theme.focus_border),
                    if watch_global {
                        theme.chrome.button_fg
                    } else {
                        theme.sidebar_header_fg
                    },
                    font,
                    hdr_icon_sz,
                );
            }
            if let Some(r) = layout.cancel_rect {
                draw_small_icon_btn(
                    scene,
                    r,
                    bounds,
                    "$(debug-stop)",
                    Some(theme.editor_error_foreground.with_alpha(0.25)),
                    theme.editor_error_foreground,
                    font,
                    hdr_icon_sz,
                );
            }

            if layout.run_all_rect.width() > 4.0 && layout.run_all_rect.height() > 4.0 {
                let run_rect = layout.run_all_rect.clamp_to_bounds(bounds);
                draw_small_icon_btn(
                    scene,
                    run_rect,
                    bounds,
                    "$(run-all)",
                    None,
                    theme.sidebar_header_fg,
                    font,
                    hdr_icon_sz,
                );
            }
        }

        // Filter bar (`@failed`, `@tag`, `@doc`, `@executed`, free text)
        if let Some(fr) = layout.filter_rect {
            let guard = self.state.read();
            let border = if guard.filter_focused {
                theme.focus_border
            } else {
                theme.panel_border
            };
            scene.push_finite_quad(
                Quad::new(fr.clamp_to_bounds(bounds))
                    .with_background(theme.editor_background)
                    .with_border(border, 1.0)
                    .with_corner_radius(2.0),
            );
            let inner = Rect::from_xywh(
                fr.min_x() + 4.0,
                fr.min_y() + 1.0,
                (fr.width() - 8.0).max(0.0),
                (fr.height() - 2.0).max(0.0),
            )
            .clamp_to_bounds(fr);
            guard.filter_input.state.render(
                &guard.filter_input.text,
                inner,
                font,
                &TextInputRenderStyle {
                    placeholder: "Filter (@failed, @tag, @doc)",
                    font_size: font.font_size * 0.78,
                    text_color: theme.editor_foreground,
                    placeholder_color: theme.tab_inactive_fg,
                    selection_bg: theme.list_active_selection_bg,
                    selection_fg: theme.tab_active_fg,
                    caret_color: theme.editor_foreground,
                    focused: guard.filter_focused,
                    caret_visible: guard.filter_focused,
                },
                scene,
            );
        }

        if layout.rows.is_empty() {
            if layout.body_rect.height() > 0.0 && layout.body_rect.width() > 0.0 {
                self.render_welcome(&layout, theme, font, scene);
            }
        } else {
            for item_layout in &layout.rows {
                let row = &item_layout.row;
                if item_layout.rect.height() <= 0.0 || item_layout.rect.width() <= 0.0 {
                    continue;
                }
                if selected_id.as_deref() == Some(row.item_id.as_str()) {
                    crate::hover::push_list_selection(
                        scene,
                        item_layout.rect.clamp_to_bounds(bounds),
                        theme,
                    );
                }

                let text_y = item_layout.rect.min_y()
                    + ((item_layout.rect.height() - font.line_height) * 0.5).max(0.0);
                let mut cur_x = item_layout.indent_x;

                // Expand/collapse chevron for parent nodes
                if let Some(chev_r) = item_layout.chevron_rect {
                    crate::section::push_twistie(
                        scene,
                        chev_r,
                        row.is_expanded,
                        theme.sidebar_header_fg,
                        font,
                    );
                    cur_x = (chev_r.max_x() + 2.0).min(item_layout.rect.max_x());
                }

                if let Some(st) = &row.state {
                    let (icon, icon_color) = match st.as_str() {
                        "passed" => ("$(pass)", theme.interactive.testing_icon_passed),
                        "failed" | "errored" => ("$(error)", theme.interactive.testing_icon_failed),
                        "skipped" => ("$(debug-step-over)", theme.tab_inactive_fg),
                        "running" => ("$(sync)", theme.focus_border),
                        "enqueued" => ("$(history)", theme.editor_warning_foreground),
                        _ => ("$(circle-large-outline)", theme.tab_inactive_fg),
                    };
                    let icon_w = push_label_glyph_runs(
                        scene,
                        icon,
                        Point::new(cur_x, text_y),
                        item_layout.rect,
                        font,
                        font.font_size,
                        icon_color,
                        false,
                        false,
                        false,
                    );
                    cur_x = (cur_x + icon_w + 5.0).min(item_layout.rect.max_x());
                }

                let action_left_x = item_layout
                    .run_btn_rect
                    .or(item_layout.cancel_btn_rect)
                    .or(item_layout.debug_btn_rect)
                    .or(item_layout.watch_btn_rect)
                    .map(|r| r.min_x() - 4.0)
                    .unwrap_or(item_layout.rect.max_x());

                let dur_size = font.font_size * 0.8;
                let dur_str = row.duration_ms.map(|ms| format!("{}ms", ms));
                let dur_w = dur_str
                    .as_ref()
                    .map(|s| font.text_width_sized(s, dur_size) + 6.0)
                    .unwrap_or(0.0);

                let label_w = (action_left_x - cur_x - dur_w - 4.0).max(0.0);
                if label_w > 0.0 {
                    let lr = Rect::from_xywh(
                        cur_x,
                        text_y,
                        label_w,
                        font.line_height.min(item_layout.rect.height()),
                    )
                    .clamp_to_bounds(item_layout.rect);
                    let fg = if row.is_controller {
                        theme.sidebar_header_fg
                    } else {
                        theme.sidebar_fg
                    };
                    let display_label = match &row.description {
                        Some(desc) if !desc.trim().is_empty() => format!("{}  {}", row.label, desc),
                        _ => row.label.clone(),
                    };
                    let _ = push_label_glyph_runs(
                        scene,
                        &display_label,
                        Point::new(cur_x, text_y),
                        lr,
                        font,
                        font.font_size * 0.9,
                        fg,
                        false,
                        false,
                        false,
                    );
                }

                if let Some(d_text) = dur_str {
                    let raw_dw = font.text_width_sized(&d_text, dur_size);
                    let dx = (action_left_x - raw_dw - 2.0).max(cur_x);
                    let dw = raw_dw.min((action_left_x - dx).max(0.0));
                    if dw > 0.0 {
                        let dr = Rect::from_xywh(
                            dx,
                            text_y,
                            dw,
                            font.line_height.min(item_layout.rect.height()),
                        )
                        .clamp_to_bounds(item_layout.rect);
                        scene.push_finite_text(
                            GlyphRun::new(
                                d_text,
                                Point::new(dx, text_y),
                                dr,
                                theme.tab_inactive_fg,
                                dur_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }

                // Inline per-test / suite action buttons
                let row_icon_sz = (font.font_size * 0.85).max(10.0);
                if let Some(r) = item_layout.run_btn_rect {
                    draw_small_icon_btn(
                        scene,
                        r,
                        bounds,
                        "$(play)",
                        None,
                        theme.editor_info_foreground,
                        font,
                        row_icon_sz,
                    );
                }
                if let Some(r) = item_layout.cancel_btn_rect {
                    draw_small_icon_btn(
                        scene,
                        r,
                        bounds,
                        "$(debug-stop)",
                        Some(theme.editor_error_foreground.with_alpha(0.25)),
                        theme.editor_error_foreground,
                        font,
                        row_icon_sz,
                    );
                }
                if let Some(r) = item_layout.debug_btn_rect {
                    draw_small_icon_btn(
                        scene,
                        r,
                        bounds,
                        "$(debug-start)",
                        None,
                        theme.editor_warning_foreground,
                        font,
                        row_icon_sz,
                    );
                }
                if let Some(r) = item_layout.watch_btn_rect {
                    draw_small_icon_btn(
                        scene,
                        r,
                        bounds,
                        "$(eye)",
                        row.is_watched.then_some(theme.focus_border),
                        if row.is_watched {
                            theme.chrome.button_fg
                        } else {
                            theme.sidebar_header_fg
                        },
                        font,
                        row_icon_sz,
                    );
                }

                if let (Some(msg), Some(d_rect)) = (&row.failure_message, item_layout.detail_rect) {
                    if d_rect.width() > 0.0 && d_rect.height() > 0.0 {
                        let mx = (item_layout.indent_x + 12.0).min(d_rect.max_x());
                        let my =
                            d_rect.min_y() + ((d_rect.height() - font.line_height) * 0.5).max(0.0);
                        let mr = Rect::from_xywh(
                            mx,
                            my,
                            (d_rect.max_x() - mx - 4.0).max(0.0),
                            font.line_height.min(d_rect.height()),
                        )
                        .clamp_to_bounds(d_rect);
                        let _ = push_label_glyph_runs(
                            scene,
                            msg,
                            Point::new(mx, my),
                            mr,
                            font,
                            font.font_size * 0.85,
                            theme.editor_error_foreground,
                            false,
                            false,
                            false,
                        );
                    }
                }
            }
        }

        // Collapsible Test Coverage Explorer section
        if let Some(ch) = layout.coverage_header_rect {
            let totals = self.coverage_totals();
            let expanded = self.state.read().coverage_section_expanded;
            let chev = if expanded {
                "$(chevron-down)"
            } else {
                "$(chevron-right)"
            };
            let clamped_ch = ch.clamp_to_bounds(bounds);
            scene.push_finite_quad(
                Quad::new(clamped_ch)
                    .with_background(theme.chrome.side_section_bg)
                    .with_border_edges(
                        theme.chrome.side_section_border,
                        Edges::new(1.0, 0.0, 0.0, 0.0),
                    ),
            );
            let ch_text_y = ch.min_y() + ((ch.height() - font.line_height) * 0.5).max(0.0);
            let _ = push_label_glyph_runs(
                scene,
                &format!(
                    "{} TEST COVERAGE  {:.1}% ({}/{})",
                    chev,
                    totals.statement_percent(),
                    totals.statement_covered,
                    totals.statement_total
                ),
                Point::new(ch.min_x() + 8.0, ch_text_y),
                Rect::from_xywh(
                    ch.min_x() + 8.0,
                    ch.min_y(),
                    (ch.width() - 16.0).max(0.0),
                    ch.height(),
                ),
                font,
                (font.font_size * 0.82).max(10.0),
                theme.sidebar_header_fg,
                true,
                false,
                false,
            );
            for (crow, cr) in &layout.coverage_rows {
                let pct_color = if crow.coverage_percent >= 80.0 {
                    Rgba::rgb(0.24, 0.80, 0.45)
                } else if crow.coverage_percent >= 50.0 {
                    theme.editor_warning_foreground
                } else {
                    theme.editor_error_foreground
                };
                let indent = 10.0 + crow.depth as f32 * 10.0;
                let line = format!("{}  {:.0}%", crow.label, crow.coverage_percent);
                let row_y = cr.min_y() + ((cr.height() - font.line_height) * 0.5).max(0.0);
                scene.push_finite_text(
                    GlyphRun::new(
                        line,
                        Point::new((cr.min_x() + indent).min(cr.max_x()), row_y),
                        *cr,
                        if crow.is_folder {
                            theme.sidebar_header_fg
                        } else {
                            pct_color
                        },
                        font.font_size * 0.88,
                    )
                    .with_font_metrics(font),
                );
            }
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let font = self.last_font.read().clone();
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let layout = self.compute_layout(bounds, &font);
                let mut hit: Option<TestingRowHit> = None;

                if layout.run_all_rect.contains(mouse.position) {
                    hit = Some(TestingRowHit::RunAll);
                } else if layout.rows.is_empty()
                    && self.filter_text_is_empty()
                    && Self::welcome_button_rect(layout.body_rect, &font).contains(mouse.position)
                {
                    self.last_action = Some(TestingAction::FindTestExtensions);
                    return EventResult::Consumed;
                } else if layout
                    .cancel_rect
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    hit = Some(TestingRowHit::CancelAll);
                } else if layout
                    .watch_rect
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    hit = Some(TestingRowHit::ToggleWatchGlobal);
                } else if layout
                    .expand_all_rect
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    hit = Some(TestingRowHit::ExpandAll);
                } else if layout
                    .collapse_all_rect
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    hit = Some(TestingRowHit::CollapseAll);
                } else if layout
                    .filter_rect
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    hit = Some(TestingRowHit::FilterInput);
                } else if layout
                    .coverage_header_rect
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    hit = Some(TestingRowHit::CoverageToggle);
                } else if let Some((crow, _)) = layout
                    .coverage_rows
                    .iter()
                    .find(|(_, r)| r.contains(mouse.position))
                {
                    if let Some(uri) = &crow.uri {
                        hit = Some(TestingRowHit::CoverageFile(uri.clone()));
                    }
                } else {
                    for item_layout in &layout.rows {
                        if item_layout
                            .chevron_rect
                            .is_some_and(|r| r.contains(mouse.position))
                        {
                            hit = Some(TestingRowHit::Chevron {
                                controller_id: item_layout.row.controller_id.clone(),
                                item_id: item_layout.row.item_id.clone(),
                                is_controller: item_layout.row.is_controller,
                            });
                            break;
                        }
                        if item_layout
                            .cancel_btn_rect
                            .is_some_and(|r| r.contains(mouse.position))
                        {
                            hit = Some(TestingRowHit::CancelController(
                                item_layout.row.controller_id.clone(),
                            ));
                            break;
                        }
                        if item_layout
                            .run_btn_rect
                            .is_some_and(|r| r.contains(mouse.position))
                        {
                            hit = Some(TestingRowHit::RunItem {
                                controller_id: item_layout.row.controller_id.clone(),
                                item_id: item_layout.row.item_id.clone(),
                                is_controller: item_layout.row.is_controller,
                            });
                            break;
                        }
                        if item_layout
                            .debug_btn_rect
                            .is_some_and(|r| r.contains(mouse.position))
                        {
                            hit = Some(TestingRowHit::DebugItem {
                                controller_id: item_layout.row.controller_id.clone(),
                                item_id: item_layout.row.item_id.clone(),
                                is_controller: item_layout.row.is_controller,
                            });
                            break;
                        }
                        if item_layout
                            .watch_btn_rect
                            .is_some_and(|r| r.contains(mouse.position))
                        {
                            hit = Some(TestingRowHit::WatchItem {
                                controller_id: item_layout.row.controller_id.clone(),
                                item_id: item_layout.row.item_id.clone(),
                                is_controller: item_layout.row.is_controller,
                            });
                            break;
                        }
                        if item_layout
                            .detail_rect
                            .is_some_and(|dr| dr.contains(mouse.position))
                        {
                            hit = Some(TestingRowHit::FailureDetail {
                                test_id: item_layout.row.item_id.clone(),
                            });
                            break;
                        }
                        if item_layout.rect.contains(mouse.position) {
                            hit = Some(TestingRowHit::Row {
                                controller_id: item_layout.row.controller_id.clone(),
                                item_id: item_layout.row.item_id.clone(),
                                uri: item_layout.row.uri.clone(),
                                is_controller: item_layout.row.is_controller,
                            });
                            break;
                        }
                    }
                }

                if !matches!(hit, Some(TestingRowHit::FilterInput)) {
                    self.state.write().filter_focused = false;
                }

                match hit {
                    Some(TestingRowHit::RunAll) => {
                        self.last_action = Some(TestingAction::RunAll);
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::CancelAll) => {
                        let first = self.state.read().active_runs.first().cloned();
                        if let Some((controller_id, run_id)) = first {
                            self.last_extended_action = Some(TestingExtendedAction::CancelRun {
                                controller_id,
                                run_id,
                            });
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::ToggleWatchGlobal) => {
                        self.toggle_global_continuous_run();
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::ExpandAll) => {
                        self.expand_all();
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::CollapseAll) => {
                        self.collapse_all();
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::FilterInput) => {
                        let mut guard = self.state.write();
                        guard.filter_focused = true;
                        if let Some(fr) = layout.filter_rect {
                            let inner = Rect::from_xywh(
                                fr.min_x() + 4.0,
                                fr.min_y() + 1.0,
                                (fr.width() - 8.0).max(0.0),
                                (fr.height() - 2.0).max(0.0),
                            );
                            let txt = guard.filter_input.text.clone();
                            guard.filter_input.state.handle_mouse_down(
                                &txt,
                                mouse,
                                inner,
                                &font,
                                font.font_size * 0.78,
                            );
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::Chevron {
                        controller_id,
                        item_id,
                        is_controller,
                    }) => {
                        if is_controller {
                            self.toggle_expand_controller(&controller_id);
                        } else {
                            self.toggle_expand_item(&controller_id, &item_id);
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::RunItem {
                        controller_id,
                        item_id,
                        is_controller,
                    }) => {
                        if is_controller {
                            self.last_action = Some(TestingAction::RunController(controller_id));
                        } else {
                            self.last_extended_action = Some(TestingExtendedAction::RunItem {
                                controller_id,
                                item_id,
                            });
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::DebugItem {
                        controller_id,
                        item_id,
                        is_controller,
                    }) => {
                        if is_controller {
                            self.last_extended_action =
                                Some(TestingExtendedAction::DebugController(controller_id));
                        } else {
                            self.last_extended_action = Some(TestingExtendedAction::DebugItem {
                                controller_id,
                                item_id,
                            });
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::WatchItem {
                        controller_id,
                        item_id,
                        is_controller,
                    }) => {
                        if is_controller {
                            let enabled = self
                                .state
                                .write()
                                .continuous_run
                                .toggle_controller(&controller_id);
                            self.last_extended_action =
                                Some(TestingExtendedAction::ToggleControllerContinuousRun {
                                    controller_id,
                                    enabled,
                                });
                        } else {
                            self.toggle_item_continuous_run(&controller_id, &item_id);
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::CancelController(cid)) => {
                        let found = self
                            .state
                            .read()
                            .active_runs
                            .iter()
                            .find(|(c, _)| c == &cid)
                            .cloned();
                        if let Some((controller_id, run_id)) = found {
                            self.last_extended_action = Some(TestingExtendedAction::CancelRun {
                                controller_id,
                                run_id,
                            });
                        }
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::FailureDetail { test_id }) => {
                        self.state.write().selected_item_id = Some(test_id.clone());
                        self.open_peek_for_test(&test_id);
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::CoverageToggle) => {
                        let mut g = self.state.write();
                        g.coverage_section_expanded = !g.coverage_section_expanded;
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::CoverageFile(uri)) => {
                        self.last_extended_action =
                            Some(TestingExtendedAction::OpenCoverageFile(uri.clone()));
                        self.last_action = Some(TestingAction::OpenUri(uri));
                        EventResult::Consumed
                    }
                    Some(TestingRowHit::Row {
                        controller_id,
                        item_id,
                        uri,
                        is_controller,
                    }) => {
                        self.state.write().selected_item_id = Some(item_id.clone());
                        if let Some(u) = uri.filter(|s| !s.trim().is_empty()) {
                            self.last_action = Some(TestingAction::OpenUri(u));
                        } else if is_controller {
                            self.last_action = Some(TestingAction::RunController(controller_id));
                        } else {
                            self.last_action = Some(TestingAction::SelectItem(item_id));
                        }
                        EventResult::Consumed
                    }
                    None => EventResult::Consumed,
                }
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) {
                    return EventResult::Ignored;
                }
                let mut guard = self.state.write();
                guard.scroll_top = (guard.scroll_top - scroll.delta_y).max(0.0);
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                // Route keys to filter input when focused
                if self.state.read().filter_focused {
                    if key.key == KeyCode::Escape {
                        self.state.write().filter_focused = false;
                        return EventResult::Consumed;
                    }
                    let (consumed, changed_text) = {
                        let mut guard = self.state.write();
                        let TestingSidebarState { filter_input, .. } = &mut *guard;
                        let outcome = filter_input.state.handle_key_down(
                            &mut filter_input.text,
                            key,
                            None,
                        );
                        (
                            outcome.consumed,
                            outcome.changed.then(|| filter_input.text.clone()),
                        )
                    };
                    if let Some(q) = changed_text {
                        self.last_extended_action = Some(TestingExtendedAction::FilterChanged(q));
                    }
                    if consumed {
                        return EventResult::Consumed;
                    }
                }

                let rows = self.flattened_rows();
                if rows.is_empty() {
                    return EventResult::Ignored;
                }
                match key.key {
                    KeyCode::ArrowDown => {
                        let mut guard = self.state.write();
                        let next_idx = guard
                            .selected_item_id
                            .as_deref()
                            .and_then(|sel| rows.iter().position(|r| r.item_id == sel))
                            .map(|i| (i + 1).min(rows.len() - 1))
                            .unwrap_or(0);
                        guard.selected_item_id = Some(rows[next_idx].item_id.clone());
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        let mut guard = self.state.write();
                        let prev_idx = guard
                            .selected_item_id
                            .as_deref()
                            .and_then(|sel| rows.iter().position(|r| r.item_id == sel))
                            .map(|i| i.saturating_sub(1))
                            .unwrap_or(0);
                        guard.selected_item_id = Some(rows[prev_idx].item_id.clone());
                        EventResult::Consumed
                    }
                    KeyCode::ArrowLeft => {
                        let sel = self.selected_item_id();
                        let Some(idx) = sel
                            .as_deref()
                            .and_then(|s| rows.iter().position(|r| r.item_id == s))
                        else {
                            return EventResult::Ignored;
                        };
                        let row = &rows[idx];
                        if row.has_children && row.is_expanded {
                            if row.is_controller {
                                self.toggle_expand_controller(&row.controller_id);
                            } else {
                                self.toggle_expand_item(&row.controller_id, &row.item_id);
                            }
                            return EventResult::Consumed;
                        }
                        if let Some(parent_id) = &row.parent_item_id {
                            self.state.write().selected_item_id = Some(parent_id.clone());
                            return EventResult::Consumed;
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowRight => {
                        let sel = self.selected_item_id();
                        let Some(idx) = sel
                            .as_deref()
                            .and_then(|s| rows.iter().position(|r| r.item_id == s))
                        else {
                            return EventResult::Ignored;
                        };
                        let row = &rows[idx];
                        if row.has_children && !row.is_expanded {
                            if row.is_controller {
                                self.toggle_expand_controller(&row.controller_id);
                            } else {
                                self.toggle_expand_item(&row.controller_id, &row.item_id);
                            }
                            return EventResult::Consumed;
                        }
                        if row.has_children
                            && row.is_expanded
                            && idx + 1 < rows.len()
                            && rows[idx + 1].depth > row.depth
                        {
                            self.state.write().selected_item_id =
                                Some(rows[idx + 1].item_id.clone());
                        }
                        EventResult::Consumed
                    }
                    KeyCode::Enter => {
                        let sel = self.selected_item_id();
                        if let Some(row) =
                            sel.and_then(|id| rows.into_iter().find(|r| r.item_id == id))
                        {
                            if let Some(u) = row.uri.filter(|s| !s.trim().is_empty()) {
                                self.last_action = Some(TestingAction::OpenUri(u));
                            } else {
                                self.last_action = Some(TestingAction::SelectItem(row.item_id));
                            }
                            return EventResult::Consumed;
                        }
                        EventResult::Ignored
                    }
                    _ => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseButton, MouseEvent};
    use serde_json::json;

    #[test]
    fn test_testing_sidebar_sync_disposed_hiding_run_all_and_uri_decode() {
        let mgr = ExtHostTestManager::new();
        let mut view = TestingSidebarView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut empty_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut empty_scene);
        assert!(empty_scene.contains_text("Testing"));
        assert!(empty_scene.contains_text("No tests have been found"));

        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "active", "label": "Cargo Suite" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "disposed", "label": "Old Suite" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "active",
                "items": [
                    { "id": "t_pass", "label": "t_pass", "children": [] },
                    { "id": "t_fail", "label": "t_fail", "uri": "file:///C:/repo/tests/my%20test.rs", "children": [] }
                ]
            }),
        )
        .unwrap();
        mgr.handle_rpc_call("tests.disposeController", &json!({ "id": "disposed" }))
            .unwrap();
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "active" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateTestState",
            &json!({ "runId": "r1", "testId": "t_pass", "state": "passed", "duration": 12 }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateTestState",
            &json!({
                "runId": "r1",
                "testId": "t_fail",
                "state": "failed",
                "duration": 45,
                "messages": [{ "message": "expected 4 got 5" }]
            }),
        )
        .unwrap();
        mgr.handle_rpc_call("tests.endTestRun", &json!({ "runId": "r1" }))
            .unwrap();

        let failed = view.sync_from_manager(&mgr);
        assert_eq!(failed, 1);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Cargo Suite"));
        assert!(!scene.contains_text("Old Suite"));
        assert!(scene.contains_text("12ms"));
        assert!(scene.contains_text("45ms"));
        assert!(scene.contains_text("expected 4 got 5"));

        let a11y = view.accessibility_nodes(bounds, &font);
        let run_bounds = a11y.iter().find(|n| n.name == "Run All").unwrap().bounds;
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    run_bounds.min_x() + run_bounds.width() * 0.5,
                    run_bounds.min_y() + run_bounds.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.last_action, Some(TestingAction::RunAll));

        let tree_node = a11y
            .iter()
            .find(|n| n.role == AccessibleRole::Tree)
            .unwrap();
        let pass_bounds = tree_node
            .children
            .iter()
            .find(|c| c.name == "t_pass")
            .unwrap()
            .bounds;
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    pass_bounds.min_x() + 10.0,
                    pass_bounds.min_y() + pass_bounds.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(TestingAction::SelectItem("t_pass".to_string()))
        );

        let fail_bounds = tree_node
            .children
            .iter()
            .find(|c| c.name == "t_fail")
            .unwrap()
            .bounds;
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    fail_bounds.min_x() + 10.0,
                    fail_bounds.min_y() + fail_bounds.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(TestingAction::OpenUri(
                "file:///C:/repo/tests/my%20test.rs".to_string()
            ))
        );

        let posix_path = decode_test_uri_to_path("file:///home/dev/my%20spec.rs").unwrap();
        assert_eq!(
            posix_path.to_string_lossy().replace('\\', "/"),
            "/home/dev/my spec.rs"
        );
        assert!(decode_test_uri_to_path("   ").is_none());

        for (w, h) in [(240.0, 180.0), (120.0, 80.0)] {
            let tiny = Rect::from_xywh(0.0, 0.0, w, h);
            let mut tiny_scene = Scene::new();
            view.render(tiny, &theme, &font, &mut tiny_scene);
            for q in tiny_scene.quads() {
                assert!(
                    q.bounds.min_x().is_finite()
                        && q.bounds.min_y().is_finite()
                        && q.bounds.width().is_finite()
                        && q.bounds.height().is_finite()
                        && q.bounds.width() >= 0.0
                        && q.bounds.height() >= 0.0
                        && q.bounds.max_x() <= w + 0.01
                        && q.bounds.max_y() <= h + 0.01
                );
            }
        }
    }

    #[test]
    fn test_tree_expand_collapse_keyboard_and_chevron_persistence() {
        let mgr = ExtHostTestManager::new();
        mgr.handle_rpc_call("tests.createController", &json!({ "id": "c", "label": "Suite" }))
            .unwrap();
        mgr.handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "c",
                "items": [{
                    "id": "mod_a",
                    "label": "mod_a",
                    "children": [
                        { "id": "t1", "label": "t1" },
                        { "id": "t2", "label": "t2" }
                    ]
                }]
            }),
        )
        .unwrap();

        let mut view = TestingSidebarView::new();
        view.sync_from_manager(&mgr);
        assert_eq!(view.flattened_rows().len(), 4); // c, mod_a, t1, t2

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 400.0);
        let font = FontMetrics::default_monospace();

        // Click chevron on mod_a collapses t1 and t2
        let layout = view.compute_layout(bounds, &font);
        let chev = layout
            .rows
            .iter()
            .find(|r| r.row.item_id == "mod_a")
            .unwrap()
            .chevron_rect
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(chev.min_x() + 4.0, chev.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.flattened_rows().len(), 2); // c, mod_a

        // ArrowRight expands mod_a back; ArrowLeft collapses again
        view.set_selected_item_id(Some("mod_a".into()));
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.flattened_rows().len(), 4);

        let snap_expanded = view.collapsed_state_snapshot();
        view.collapse_all();
        assert_eq!(view.flattened_rows().len(), 1);
        let snap_collapsed = view.collapsed_state_snapshot();
        view.expand_all();
        assert_eq!(view.flattened_rows().len(), 4);
        view.restore_collapsed_state(snap_collapsed);
        assert_eq!(view.flattened_rows().len(), 1);
        view.restore_collapsed_state(snap_expanded);
        assert_eq!(view.flattened_rows().len(), 4);
    }

    #[test]
    fn test_continuous_run_results_panel_peek_diff_cursor_and_coverage() {
        let mgr = ExtHostTestManager::new();
        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "rust", "label": "Cargo" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "rust",
                "items": [{
                    "id": "suite_math",
                    "label": "math",
                    "uri": "file:///repo/tests/math.rs",
                    "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 40, "character": 0 } },
                    "children": [
                        {
                            "id": "t_add",
                            "label": "test_add",
                            "uri": "file:///repo/tests/math.rs",
                            "tags": ["unit"],
                            "range": { "start": { "line": 5, "character": 0 }, "end": { "line": 15, "character": 0 } }
                        },
                        {
                            "id": "t_div",
                            "label": "test_div",
                            "uri": "file:///repo/tests/math.rs",
                            "tags": ["slow"],
                            "range": { "start": { "line": 20, "character": 0 }, "end": { "line": 30, "character": 0 } }
                        }
                    ]
                }]
            }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "run_1", "controllerId": "rust", "name": "Watch" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.appendRunOutput",
            &json!({ "runId": "run_1", "output": "\x1b[32mrunning 2 tests\x1b[0m\n\x1b[31mFAILED test_div\x1b[0m\n" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateTestState",
            &json!({ "runId": "run_1", "testId": "t_add", "state": "passed", "duration": 3 }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateTestState",
            &json!({
                "runId": "run_1",
                "testId": "t_div",
                "state": "failed",
                "duration": 9,
                "messages": [{
                    "message": "assertion failed at src/math.rs:12:5",
                    "expectedOutput": "value = 42",
                    "actualOutput": "value = 0"
                }]
            }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.addCoverage",
            &json!({
                "runId": "run_1",
                "coverage": {
                    "uri": "file:///repo/src/math.rs",
                    "statementCoverage": { "covered": 2, "total": 4 },
                    "details": [
                        { "executed": 1, "location": { "line": 10, "character": 0 } },
                        { "executed": 0, "location": { "line": 12, "character": 0 } }
                    ]
                }
            }),
        )
        .unwrap();
        mgr.handle_rpc_call("tests.endTestRun", &json!({ "runId": "run_1" }))
            .unwrap();

        let mut view = TestingSidebarView::new();
        assert_eq!(view.sync_from_manager(&mgr), 1);

        // RunOutputAppended consumed into TestResultsPanelView
        let hist = view.active_run_history().unwrap();
        assert_eq!(hist.passed, 1);
        assert_eq!(hist.failed, 1);
        assert_eq!(hist.plain_output_lines(), vec!["running 2 tests", "FAILED test_div"]);

        // TestResultsPanelView renders ANSI cleanly without escape noise
        let mut rscene = Scene::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        view.render_results_panel(Rect::from_xywh(0.0, 0.0, 600.0, 220.0), &theme, &font, &mut rscene);
        assert!(!rscene.contains_text("\x1b["));
        assert!(rscene.contains_text("running 2 tests"));

        // Inline Test Peek diff + clickable stack frames
        assert!(view.open_peek_for_test("t_div"));
        let diff = view.current_peek_diff();
        assert_eq!(diff.len(), 2);
        let failure = view.current_peek_failure().unwrap();
        assert_eq!(failure.stack_frames.len(), 1);
        assert_eq!(failure.stack_frames[0].line, Some(12));

        // Run at Cursor picks innermost enclosing item (`t_add`, NOT outer `suite_math`)
        assert_eq!(
            view.find_test_at_cursor("file:///repo/tests/math.rs", 10),
            Some(("rust".to_string(), "t_add".to_string()))
        );
        assert_eq!(
            view.debug_at_cursor("file:///repo/tests/math.rs", 25),
            Some(TestingExtendedAction::DebugAtCursor {
                controller_id: "rust".to_string(),
                item_id: "t_div".to_string(),
            })
        );

        // Filter bar (`@failed @slow`) preserves ancestor `suite_math`
        view.set_filter_query("@failed @slow");
        let frows = view.flattened_rows();
        let fids: Vec<&str> = frows.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(fids, vec!["rust", "suite_math", "t_div"]);
        view.set_filter_query("");

        // Continuous run watch mode invalidation on save
        view.toggle_item_continuous_run("rust", "t_add");
        let triggers = view.on_file_saved("file:///repo/tests/math.rs");
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].include_item_ids, vec!["t_add"]);

        // Gutter coverage markers (green line 10, red line 12)
        let markers = view.gutter_coverage_for_uri("file:///repo/src/math.rs");
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].status, LineCoverageStatus::Covered);
        assert_eq!(markers[1].status, LineCoverageStatus::Uncovered);

        // Clear history
        view.clear_results_history(false);
        assert!(view.run_history().is_empty());
    }
}
