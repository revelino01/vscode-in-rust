//! Test Results panel consuming `ExtTestEvent::RunOutputAppended` (run history list,
//! ANSI-rendered output log, per-test duration/status/stack frames, and clear history).

use crate::output_panel::ansi::{parse_ansi_line, strip_ansi};
use crate::testing::diff_peek::{parse_test_failure_message, TestFailureDetail, TestStackFrame};
use parking_lot::RwLock;
use rustcode_ext_host::testing::{ExtHostTestManager, ExtTestItemState, ExtTestRunState};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, Point, Quad, Rect, Rgba, Scene,
    View, WorkbenchThemeStyles,
};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestResultsAction {
    SelectRun(String),
    CancelRun { controller_id: String, run_id: String },
    ClearHistory,
    OpenTestPeek(String),
    OpenStackFrame(TestStackFrame),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunItemSummary {
    pub test_id: String,
    pub label: String,
    pub state: String,
    pub duration_ms: Option<u64>,
    pub failures: Vec<TestFailureDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunHistoryEntry {
    pub run_id: String,
    pub controller_id: String,
    pub name: String,
    pub sequence: u64,
    pub is_ended: bool,
    pub is_cancelled: bool,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total_duration_ms: u64,
    pub output_raw: String,
    pub per_test: Vec<TestRunItemSummary>,
}

impl TestRunHistoryEntry {
    pub fn plain_output_lines(&self) -> Vec<String> {
        self.output_raw.lines().map(strip_ansi).collect()
    }
}

#[derive(Debug, Clone)]
enum ResultsHit {
    ClearHistory,
    CancelActive,
    SelectRun(String),
    SelectTest(String),
    StackFrame(TestStackFrame),
}

pub struct TestResultsPanelView {
    pub runs: Vec<TestRunHistoryEntry>,
    pub active_run_id: Option<String>,
    pub selected_test_id: Option<String>,
    pub output_scroll_top: f32,
    pub last_action: Option<TestResultsAction>,
    next_seq: u64,
    hits: RwLock<Vec<(Rect, ResultsHit)>>,
}

impl Default for TestResultsPanelView {
    fn default() -> Self {
        Self::new()
    }
}

impl TestResultsPanelView {
    pub fn new() -> Self {
        Self {
            runs: Vec::new(),
            active_run_id: None,
            selected_test_id: None,
            output_scroll_top: 0.0,
            last_action: None,
            next_seq: 0,
            hits: RwLock::new(Vec::new()),
        }
    }

    pub fn active_run(&self) -> Option<&TestRunHistoryEntry> {
        let id = self.active_run_id.as_deref()?;
        self.runs.iter().find(|r| r.run_id == id)
    }

    pub fn select_run(&mut self, run_id: &str) -> bool {
        if self.runs.iter().any(|r| r.run_id == run_id) {
            self.active_run_id = Some(run_id.to_string());
            self.selected_test_id = None;
            self.output_scroll_top = 0.0;
            true
        } else {
            false
        }
    }

    /// Consumes a live `ExtTestEvent::RunOutputAppended` chunk directly into run history.
    pub fn append_run_output(&mut self, run_id: &str, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        if let Some(entry) = self.runs.iter_mut().find(|r| r.run_id == run_id) {
            entry.output_raw.push_str(chunk);
        } else {
            self.next_seq += 1;
            self.runs.push(TestRunHistoryEntry {
                run_id: run_id.to_string(),
                controller_id: String::new(),
                name: run_id.to_string(),
                sequence: self.next_seq,
                is_ended: false,
                is_cancelled: false,
                passed: 0,
                failed: 0,
                skipped: 0,
                total_duration_ms: 0,
                output_raw: chunk.to_string(),
                per_test: Vec::new(),
            });
            self.active_run_id = Some(run_id.to_string());
        }
    }

    /// Upserts a `TestRunHistoryEntry` from an `ExtTestRunState` snapshot.
    pub fn upsert_from_run_state(
        &mut self,
        run: &ExtTestRunState,
        is_cancelled: bool,
        item_labels: &HashMap<String, (String, Option<String>)>,
    ) {
        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut skipped = 0usize;
        let mut total_duration_ms = 0u64;

        let mut per_test: Vec<TestRunItemSummary> = run
            .results
            .values()
            .map(|rec| {
                match rec.state.as_str() {
                    "passed" => passed += 1,
                    "failed" | "errored" => failed += 1,
                    "skipped" => skipped += 1,
                    _ => {}
                }
                total_duration_ms = total_duration_ms.saturating_add(rec.duration.unwrap_or(0));
                let (label, uri) = item_labels
                    .get(&rec.test_id)
                    .cloned()
                    .unwrap_or_else(|| (rec.test_id.clone(), None));
                let failures: Vec<TestFailureDetail> = rec
                    .messages
                    .iter()
                    .filter_map(|m| {
                        parse_test_failure_message(
                            &run.controller_id,
                            &rec.test_id,
                            &label,
                            uri.as_deref(),
                            m,
                        )
                    })
                    .collect();
                TestRunItemSummary {
                    test_id: rec.test_id.clone(),
                    label,
                    state: rec.state.clone(),
                    duration_ms: rec.duration,
                    failures,
                }
            })
            .collect();
        per_test.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.test_id.cmp(&b.test_id)));

        let display_name = run
            .name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Run {}", run.run_id));

        if let Some(existing) = self.runs.iter_mut().find(|r| r.run_id == run.run_id) {
            existing.controller_id = run.controller_id.clone();
            existing.name = display_name;
            existing.is_ended = run.is_ended;
            existing.is_cancelled = is_cancelled;
            existing.passed = passed;
            existing.failed = failed;
            existing.skipped = skipped;
            existing.total_duration_ms = total_duration_ms;
            if run.output.len() >= existing.output_raw.len() {
                existing.output_raw = run.output.clone();
            }
            existing.per_test = per_test;
        } else {
            self.next_seq += 1;
            self.runs.push(TestRunHistoryEntry {
                run_id: run.run_id.clone(),
                controller_id: run.controller_id.clone(),
                name: display_name,
                sequence: self.next_seq,
                is_ended: run.is_ended,
                is_cancelled,
                passed,
                failed,
                skipped,
                total_duration_ms,
                output_raw: run.output.clone(),
                per_test,
            });
            self.active_run_id = Some(run.run_id.clone());
        }
    }

    /// Synchronizes all runs directly from `ExtHostTestManager`.
    pub fn sync_from_manager(&mut self, mgr: &ExtHostTestManager) {
        let mut label_map = HashMap::new();
        for ctrl in mgr.list_controllers() {
            collect_labels(&ctrl.items, &mut label_map);
        }
        for run in mgr.list_runs_ordered() {
            let cancelled = mgr.is_run_cancelled(&run.run_id);
            self.upsert_from_run_state(&run, cancelled, &label_map);
        }
    }

    /// Clears completed runs from history (retains still-running ones unless `include_active`).
    pub fn clear_history(&mut self, include_active: bool) {
        if include_active {
            self.runs.clear();
        } else {
            self.runs.retain(|r| !r.is_ended);
        }
        if !self
            .active_run_id
            .as_deref()
            .is_some_and(|id| self.runs.iter().any(|r| r.run_id == id))
        {
            self.active_run_id = self.runs.last().map(|r| r.run_id.clone());
        }
        self.selected_test_id = None;
        self.output_scroll_top = 0.0;
        self.last_action = Some(TestResultsAction::ClearHistory);
    }

    pub fn invalidate_controller(&mut self, controller_id: &str) {
        self.runs.retain(|r| r.controller_id != controller_id);
        if !self
            .active_run_id
            .as_deref()
            .is_some_and(|id| self.runs.iter().any(|r| r.run_id == id))
        {
            self.active_run_id = self.runs.last().map(|r| r.run_id.clone());
        }
    }
}

fn collect_labels(items: &[ExtTestItemState], out: &mut HashMap<String, (String, Option<String>)>) {
    let mut stack: Vec<&ExtTestItemState> = items.iter().rev().collect();
    while let Some(item) = stack.pop() {
        out.insert(item.id.clone(), (item.label.clone(), item.uri.clone()));
        for child in item.children.iter().rev() {
            stack.push(child);
        }
    }
}

impl View for TestResultsPanelView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            self.hits.write().clear();
            return;
        }
        let mut hits = Vec::new();
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.panel_bg));

        let toolbar_h = 26.0f32.min(bounds.height());
        let toolbar = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_finite_quad(
            Quad::new(toolbar)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );
        scene.push_finite_text(GlyphRun::new(
            format!("TEST RESULTS ({})", self.runs.len()),
            Point::new(toolbar.min_x() + 8.0, toolbar.min_y() + 4.0),
            toolbar,
            theme.sidebar_header_fg,
            font.font_size * 0.82,
        ));

        let clear_w = 52.0f32.min((toolbar.width() * 0.25).max(0.0));
        let btn_h = (toolbar_h - 6.0).max(0.0);
        let clear_r = Rect::from_xywh(
            (toolbar.max_x() - 6.0 - clear_w).max(toolbar.min_x()),
            toolbar.min_y() + 3.0,
            clear_w,
            btn_h,
        );
        if clear_r.width() > 4.0 {
            scene.push_finite_quad(
                Quad::new(clear_r)
                    .with_background(theme.tab_inactive_bg)
                    .with_border(theme.panel_border, 1.0)
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(GlyphRun::new(
                "Clear".to_string(),
                Point::new(clear_r.min_x() + 8.0, clear_r.min_y() + 2.0),
                clear_r,
                theme.tab_active_fg,
                font.font_size * 0.8,
            ));
            hits.push((clear_r, ResultsHit::ClearHistory));
        }

        if let Some(active) = self.active_run() {
            if !active.is_ended {
                let cancel_w = 54.0f32.min((toolbar.width() * 0.25).max(0.0));
                let cancel_r = Rect::from_xywh(
                    (clear_r.min_x() - 4.0 - cancel_w).max(toolbar.min_x()),
                    toolbar.min_y() + 3.0,
                    cancel_w,
                    btn_h,
                );
                if cancel_r.width() > 4.0 {
                    scene.push_finite_quad(
                        Quad::new(cancel_r)
                            .with_background(theme.editor_error_foreground.with_alpha(0.3))
                            .with_border(theme.editor_error_foreground, 1.0)
                            .with_corner_radius(3.0),
                    );
                    scene.push_finite_text(GlyphRun::new(
                        "Cancel".to_string(),
                        Point::new(cancel_r.min_x() + 6.0, cancel_r.min_y() + 2.0),
                        cancel_r,
                        theme.tab_active_fg,
                        font.font_size * 0.8,
                    ));
                    hits.push((cancel_r, ResultsHit::CancelActive));
                }
            }
        }

        let body = Rect::from_xywh(
            bounds.min_x(),
            toolbar.max_y(),
            bounds.width(),
            (bounds.height() - toolbar_h).max(0.0),
        );
        if self.runs.is_empty() {
            scene.push_finite_text(GlyphRun::new(
                "No test runs recorded.".to_string(),
                Point::new(body.min_x() + 12.0, body.min_y() + 10.0),
                body,
                theme.tab_inactive_fg,
                font.font_size * 0.88,
            ));
            *self.hits.write() = hits;
            return;
        }

        // Split: left run history + per-test list (35%), right ANSI output log (65%)
        let left_w = (body.width() * 0.35).clamp(110.0, 260.0).min(body.width() * 0.6);
        let left_r = Rect::from_xywh(body.min_x(), body.min_y(), left_w, body.height());
        let right_r = Rect::from_xywh(
            left_r.max_x(),
            body.min_y(),
            (body.width() - left_w).max(0.0),
            body.height(),
        );

        scene.push_finite_quad(
            Quad::new(left_r)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        let row_h = (font.line_height + 4.0).max(20.0);
        scene.push_clip(left_r);
        let mut ly = left_r.min_y() + 4.0;
        for run in self.runs.iter().rev() {
            if ly >= left_r.max_y() {
                break;
            }
            let rr = Rect::from_xywh(left_r.min_x(), ly, left_r.width(), row_h)
                .clamp_to_bounds(left_r);
            let is_sel = self.active_run_id.as_deref() == Some(run.run_id.as_str());
            if is_sel {
                scene.push_finite_quad(
                    Quad::new(rr).with_background(theme.list_active_selection_bg),
                );
            }
            let status_tag = if run.is_cancelled {
                "[CANCEL]"
            } else if !run.is_ended {
                "[RUN]"
            } else if run.failed > 0 {
                "[FAIL]"
            } else {
                "[PASS]"
            };
            let color = if run.failed > 0 {
                theme.editor_error_foreground
            } else if run.is_cancelled {
                theme.editor_warning_foreground
            } else if run.is_ended {
                theme.editor_info_foreground
            } else {
                theme.activity_bar_active_border
            };
            let summary = format!(
                "{} {} ({}/{} {}ms)",
                status_tag,
                run.name,
                run.passed,
                run.passed + run.failed + run.skipped,
                run.total_duration_ms
            );
            scene.push_finite_text(GlyphRun::new(
                summary,
                Point::new(rr.min_x() + 6.0, rr.min_y() + 2.0),
                rr,
                color,
                font.font_size * 0.8,
            ));
            hits.push((rr, ResultsHit::SelectRun(run.run_id.clone())));
            ly += row_h;

            if is_sel {
                for item in &run.per_test {
                    if ly >= left_r.max_y() {
                        break;
                    }
                    let tr = Rect::from_xywh(left_r.min_x() + 12.0, ly, (left_r.width() - 12.0).max(0.0), row_h)
                        .clamp_to_bounds(left_r);
                    let dur = item
                        .duration_ms
                        .map(|d| format!(" {d}ms"))
                        .unwrap_or_default();
                    let tcolor = match item.state.as_str() {
                        "passed" => theme.editor_info_foreground,
                        "failed" | "errored" => theme.editor_error_foreground,
                        "skipped" => theme.editor_warning_foreground,
                        _ => theme.sidebar_fg,
                    };
                    scene.push_finite_text(GlyphRun::new(
                        format!("[{}] {}{}", item.state, item.label, dur),
                        Point::new(tr.min_x() + 4.0, tr.min_y() + 2.0),
                        tr,
                        tcolor,
                        font.font_size * 0.78,
                    ));
                    hits.push((tr, ResultsHit::SelectTest(item.test_id.clone())));
                    ly += row_h;

                    for f in &item.failures {
                        for frame in &f.stack_frames {
                            if ly >= left_r.max_y() {
                                break;
                            }
                            let fr = Rect::from_xywh(
                                left_r.min_x() + 22.0,
                                ly,
                                (left_r.width() - 24.0).max(0.0),
                                row_h,
                            )
                            .clamp_to_bounds(left_r);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    frame.label.clone(),
                                    Point::new(fr.min_x(), fr.min_y() + 2.0),
                                    fr,
                                    Rgba::rgb(0.35, 0.68, 0.98),
                                    font.font_size * 0.75,
                                )
                                .with_style(false, false, true),
                            );
                            hits.push((fr, ResultsHit::StackFrame(frame.clone())));
                            ly += row_h;
                        }
                    }
                }
            }
        }
        scene.pop_clip();

        // Right side: ANSI-rendered output log
        scene.push_clip(right_r);
        if let Some(active) = self.active_run() {
            let line_h = font.line_height.max(16.0);
            let font_size = font.font_size * 0.86;
            let lines: Vec<&str> = active.output_raw.lines().collect();
            let mut ry = right_r.min_y() + 4.0 - self.output_scroll_top.max(0.0);
            for raw in lines {
                if ry + line_h < right_r.min_y() {
                    ry += line_h;
                    continue;
                }
                if ry > right_r.max_y() {
                    break;
                }
                let parsed = parse_ansi_line(raw);
                let mut rx = right_r.min_x() + 8.0;
                for sp in parsed.spans {
                    let w = font.text_width_sized(&sp.text, font_size);
                    if let Some(bg) = sp.style.bg {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(rx, ry, w.max(1.0), line_h))
                                .with_background(bg),
                        );
                    }
                    let rem_w = (right_r.max_x() - rx - 4.0).max(0.0);
                    if rem_w > 0.0 {
                        scene.push_finite_text(
                            GlyphRun::new(
                                sp.text,
                                Point::new(rx, ry),
                                Rect::from_xywh(rx, ry, rem_w, line_h),
                                sp.style.fg.unwrap_or(theme.editor_foreground),
                                font_size,
                            )
                            .with_style(sp.style.bold, sp.style.italic, sp.style.underline)
                            .with_strikethrough(sp.style.strikethrough),
                        );
                    }
                    rx += w;
                }
                ry += line_h;
            }
        }
        scene.pop_clip();

        *self.hits.write() = hits;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(m) => {
                if !bounds.contains(m.position) {
                    return EventResult::Ignored;
                }
                let hits = self.hits.read().clone();
                for (r, h) in hits.into_iter().rev() {
                    if r.contains(m.position) {
                        match h {
                            ResultsHit::ClearHistory => {
                                self.clear_history(false);
                            }
                            ResultsHit::CancelActive => {
                                if let Some(active) = self.active_run().cloned() {
                                    self.last_action = Some(TestResultsAction::CancelRun {
                                        controller_id: active.controller_id,
                                        run_id: active.run_id,
                                    });
                                }
                            }
                            ResultsHit::SelectRun(rid) => {
                                if self.select_run(&rid) {
                                    self.last_action = Some(TestResultsAction::SelectRun(rid));
                                }
                            }
                            ResultsHit::SelectTest(tid) => {
                                self.selected_test_id = Some(tid.clone());
                                self.last_action = Some(TestResultsAction::OpenTestPeek(tid));
                            }
                            ResultsHit::StackFrame(frame) => {
                                self.last_action = Some(TestResultsAction::OpenStackFrame(frame));
                            }
                        }
                        return EventResult::Consumed;
                    }
                }
                EventResult::Consumed
            }
            InputEvent::ScrollWheel(s) => {
                if !bounds.contains(s.position) {
                    return EventResult::Ignored;
                }
                self.output_scroll_top = (self.output_scroll_top - s.delta_y).max(0.0);
                EventResult::Consumed
            }
            InputEvent::KeyDown(k) => match k.key {
                KeyCode::Home => {
                    self.output_scroll_top = 0.0;
                    EventResult::Consumed
                }
                KeyCode::PageDown => {
                    self.output_scroll_top += bounds.height().max(40.0) * 0.8;
                    EventResult::Consumed
                }
                KeyCode::PageUp => {
                    self.output_scroll_top =
                        (self.output_scroll_top - bounds.height().max(40.0) * 0.8).max(0.0);
                    EventResult::Consumed
                }
                _ => EventResult::Ignored,
            },
            _ => EventResult::Ignored,
        }
    }
}
