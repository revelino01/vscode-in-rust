//! Inline Test Peek diff widget & model: expected vs actual line/word diff, error message,
//! clickable stack trace frames, and prev/next failure cycling.

use crate::output_panel::highlight::detect_file_links;
use parking_lot::RwLock;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, Point, Quad, Rect, Rgba, Scene,
    WorkbenchThemeStyles,
};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestStackFrame {
    pub label: String,
    pub uri: Option<String>,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFailureDetail {
    pub controller_id: String,
    pub test_id: String,
    pub test_label: String,
    pub uri: Option<String>,
    pub line: Option<u32>,
    pub message: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub stack_frames: Vec<TestStackFrame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Removed,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineDiffSpan {
    pub text: String,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestDiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
    pub word_spans: Vec<InlineDiffSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestPeekAction {
    Close,
    PrevFailure(usize),
    NextFailure(usize),
    OpenStackFrame(TestStackFrame),
}

/// Extracts structured `TestFailureDetail` entries from a VS Code `TestMessage` JSON value.
pub fn parse_test_failure_message(
    controller_id: &str,
    test_id: &str,
    test_label: &str,
    fallback_uri: Option<&str>,
    val: &Value,
) -> Option<TestFailureDetail> {
    let message = match val {
        Value::String(s) if !s.trim().is_empty() => s.clone(),
        Value::Object(obj) => match obj.get("message") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            Some(Value::Object(inner)) => inner
                .get("value")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())?
                .to_string(),
            _ => return None,
        },
        _ => return None,
    };

    let obj = val.as_object();
    let expected = obj
        .and_then(|o| o.get("expectedOutput").or_else(|| o.get("expected")))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let actual = obj
        .and_then(|o| o.get("actualOutput").or_else(|| o.get("actual")))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let (loc_uri, loc_line) = obj
        .and_then(|o| o.get("location"))
        .and_then(Value::as_object)
        .map(|loc| {
            let u = loc
                .get("uri")
                .and_then(|v| v.as_str().or_else(|| v.get("path").and_then(Value::as_str)))
                .map(ToString::to_string);
            let l = loc
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(Value::as_u64)
                .map(|n| n as u32 + 1)
                .or_else(|| loc.get("line").and_then(Value::as_u64).map(|n| n as u32 + 1));
            (u, l)
        })
        .unwrap_or((None, None));

    let mut stack_frames = Vec::new();
    if let Some(arr) = obj.and_then(|o| o.get("stackTrace")).and_then(Value::as_array) {
        for frame in arr {
            if let Some(fobj) = frame.as_object() {
                let label = fobj
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("<frame>")
                    .to_string();
                let uri = fobj
                    .get("uri")
                    .and_then(|v| v.as_str().or_else(|| v.get("path").and_then(Value::as_str)))
                    .map(ToString::to_string);
                let path = uri.as_deref().map(|u| {
                    rustcode_platform::file_uri_to_path(u)
                        .to_string_lossy()
                        .into_owned()
                });
                let pos = fobj.get("position").and_then(Value::as_object);
                let line = pos
                    .and_then(|p| p.get("line"))
                    .and_then(Value::as_u64)
                    .map(|n| n as u32 + 1)
                    .or_else(|| fobj.get("line").and_then(Value::as_u64).map(|n| n as u32));
                let column = pos
                    .and_then(|p| p.get("character"))
                    .and_then(Value::as_u64)
                    .map(|n| n as u32 + 1)
                    .or_else(|| fobj.get("column").and_then(Value::as_u64).map(|n| n as u32));
                stack_frames.push(TestStackFrame {
                    label,
                    uri,
                    path,
                    line,
                    column,
                });
            }
        }
    }

    // Fallback: extract clickable file:line:col stack frames directly from message text
    if stack_frames.is_empty() {
        for line_str in message.lines() {
            for link in detect_file_links(line_str) {
                let uri = if link.is_uri {
                    Some(link.raw.clone())
                } else {
                    Some(rustcode_platform::path_to_file_uri(std::path::Path::new(
                        &link.path,
                    )))
                };
                stack_frames.push(TestStackFrame {
                    label: line_str.trim().to_string(),
                    uri,
                    path: Some(link.path),
                    line: link.line,
                    column: link.column,
                });
            }
        }
    }

    Some(TestFailureDetail {
        controller_id: controller_id.to_string(),
        test_id: test_id.to_string(),
        test_label: test_label.to_string(),
        uri: loc_uri.or_else(|| fallback_uri.map(ToString::to_string)),
        line: loc_line,
        message,
        expected,
        actual,
        stack_frames,
    })
}

/// Computes an LCS line diff between `expected` (removed/old) and `actual` (added/new),
/// enriching paired adjacent Removed+Added lines with word-level `InlineDiffSpan`s.
pub fn compute_line_diff(expected: &str, actual: &str) -> Vec<TestDiffLine> {
    let old_lines: Vec<&str> = expected.lines().collect();
    let new_lines: Vec<&str> = actual.lines().collect();
    let m = old_lines.len();
    let n = new_lines.len();

    // Guard DP memory for pathological huge test outputs
    if m.saturating_mul(n) > 250_000 {
        let mut fallback = Vec::with_capacity(m + n);
        for (i, l) in old_lines.iter().enumerate() {
            fallback.push(TestDiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(i + 1),
                new_line: None,
                text: (*l).to_string(),
                word_spans: vec![InlineDiffSpan {
                    text: (*l).to_string(),
                    changed: true,
                }],
            });
        }
        for (j, l) in new_lines.iter().enumerate() {
            fallback.push(TestDiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(j + 1),
                text: (*l).to_string(),
                word_spans: vec![InlineDiffSpan {
                    text: (*l).to_string(),
                    changed: true,
                }],
            });
        }
        return fallback;
    }

    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if old_lines[i] == new_lines[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let mut raw = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old_lines[i] == new_lines[j] {
            raw.push(TestDiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(i + 1),
                new_line: Some(j + 1),
                text: old_lines[i].to_string(),
                word_spans: vec![InlineDiffSpan {
                    text: old_lines[i].to_string(),
                    changed: false,
                }],
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            raw.push(TestDiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(i + 1),
                new_line: None,
                text: old_lines[i].to_string(),
                word_spans: Vec::new(),
            });
            i += 1;
        } else {
            raw.push(TestDiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(j + 1),
                text: new_lines[j].to_string(),
                word_spans: Vec::new(),
            });
            j += 1;
        }
    }
    while i < m {
        raw.push(TestDiffLine {
            kind: DiffLineKind::Removed,
            old_line: Some(i + 1),
            new_line: None,
            text: old_lines[i].to_string(),
            word_spans: Vec::new(),
        });
        i += 1;
    }
    while j < n {
        raw.push(TestDiffLine {
            kind: DiffLineKind::Added,
            old_line: None,
            new_line: Some(j + 1),
            text: new_lines[j].to_string(),
            word_spans: Vec::new(),
        });
        j += 1;
    }

    // Annotate paired Removed/Added blocks with word-level diffs
    let mut k = 0usize;
    while k < raw.len() {
        if raw[k].kind == DiffLineKind::Removed {
            let rem_start = k;
            while k < raw.len() && raw[k].kind == DiffLineKind::Removed {
                k += 1;
            }
            let rem_end = k;
            let add_start = k;
            while k < raw.len() && raw[k].kind == DiffLineKind::Added {
                k += 1;
            }
            let add_end = k;
            let pairs = (rem_end - rem_start).min(add_end - add_start);
            for p in 0..pairs {
                let (old_sp, new_sp) =
                    compute_word_diff(&raw[rem_start + p].text, &raw[add_start + p].text);
                raw[rem_start + p].word_spans = old_sp;
                raw[add_start + p].word_spans = new_sp;
            }
            for item in &mut raw[rem_start + pairs..rem_end] {
                item.word_spans = vec![InlineDiffSpan {
                    text: item.text.clone(),
                    changed: true,
                }];
            }
            for item in &mut raw[add_start + pairs..add_end] {
                item.word_spans = vec![InlineDiffSpan {
                    text: item.text.clone(),
                    changed: true,
                }];
            }
        } else {
            if raw[k].kind == DiffLineKind::Added && raw[k].word_spans.is_empty() {
                raw[k].word_spans = vec![InlineDiffSpan {
                    text: raw[k].text.clone(),
                    changed: true,
                }];
            }
            k += 1;
        }
    }

    raw
}

fn tokenize_words(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut cur_kind: Option<u8> = None;
    for ch in s.chars() {
        let kind = if ch.is_alphanumeric() || ch == '_' {
            0
        } else if ch.is_whitespace() {
            1
        } else {
            2
        };
        if cur_kind == Some(kind) && kind != 2 {
            cur.push(ch);
        } else {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
            cur_kind = Some(kind);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Computes word-level inline diff spans for `(expected_line, actual_line)`.
pub fn compute_word_diff(
    expected_line: &str,
    actual_line: &str,
) -> (Vec<InlineDiffSpan>, Vec<InlineDiffSpan>) {
    let a = tokenize_words(expected_line);
    let b = tokenize_words(actual_line);
    let m = a.len();
    let n = b.len();
    if m.saturating_mul(n) > 40_000 {
        return (
            vec![InlineDiffSpan {
                text: expected_line.to_string(),
                changed: true,
            }],
            vec![InlineDiffSpan {
                text: actual_line.to_string(),
                changed: true,
            }],
        );
    }
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut old_out: Vec<InlineDiffSpan> = Vec::new();
    let mut new_out: Vec<InlineDiffSpan> = Vec::new();
    let push_merged = |list: &mut Vec<InlineDiffSpan>, text: &str, changed: bool| {
        if let Some(last) = list.last_mut() {
            if last.changed == changed {
                last.text.push_str(text);
                return;
            }
        }
        list.push(InlineDiffSpan {
            text: text.to_string(),
            changed,
        });
    };

    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if a[i] == b[j] {
            push_merged(&mut old_out, &a[i], false);
            push_merged(&mut new_out, &b[j], false);
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            push_merged(&mut old_out, &a[i], true);
            i += 1;
        } else {
            push_merged(&mut new_out, &b[j], true);
            j += 1;
        }
    }
    while i < m {
        push_merged(&mut old_out, &a[i], true);
        i += 1;
    }
    while j < n {
        push_merged(&mut new_out, &b[j], true);
        j += 1;
    }
    (old_out, new_out)
}

#[derive(Debug, Clone)]
enum PeekHit {
    Prev,
    Next,
    Close,
    StackFrame(usize),
}

/// Interactive inline Test Peek overlay widget holding all active failures for prev/next cycling.
#[derive(Debug, Default)]
pub struct TestPeekView {
    pub open: bool,
    pub failures: Vec<TestFailureDetail>,
    pub current_index: usize,
    pub scroll_top: f32,
    pub last_action: Option<TestPeekAction>,
    hits: RwLock<Vec<(Rect, PeekHit)>>,
}

impl TestPeekView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_failures(&mut self, failures: Vec<TestFailureDetail>) {
        self.failures = failures;
        if self.failures.is_empty() {
            self.current_index = 0;
            self.open = false;
        } else if self.current_index >= self.failures.len() {
            self.current_index = 0;
        }
    }

    pub fn open_for_test(&mut self, test_id: &str) -> bool {
        if let Some(pos) = self.failures.iter().position(|f| f.test_id == test_id) {
            self.current_index = pos;
            self.scroll_top = 0.0;
            self.open = true;
            true
        } else {
            false
        }
    }

    pub fn open_index(&mut self, index: usize) -> bool {
        if index < self.failures.len() {
            self.current_index = index;
            self.scroll_top = 0.0;
            self.open = true;
            true
        } else {
            false
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.last_action = Some(TestPeekAction::Close);
    }

    pub fn current(&self) -> Option<&TestFailureDetail> {
        self.failures.get(self.current_index)
    }

    pub fn next_failure(&mut self) -> Option<&TestFailureDetail> {
        if self.failures.is_empty() {
            return None;
        }
        self.current_index = (self.current_index + 1) % self.failures.len();
        self.scroll_top = 0.0;
        self.open = true;
        self.last_action = Some(TestPeekAction::NextFailure(self.current_index));
        self.failures.get(self.current_index)
    }

    pub fn prev_failure(&mut self) -> Option<&TestFailureDetail> {
        if self.failures.is_empty() {
            return None;
        }
        self.current_index = if self.current_index == 0 {
            self.failures.len() - 1
        } else {
            self.current_index - 1
        };
        self.scroll_top = 0.0;
        self.open = true;
        self.last_action = Some(TestPeekAction::PrevFailure(self.current_index));
        self.failures.get(self.current_index)
    }

    /// Computes line/word diff rows for the active failure when `expected` and `actual` exist.
    pub fn current_diff_lines(&self) -> Vec<TestDiffLine> {
        let Some(cur) = self.current() else {
            return Vec::new();
        };
        match (cur.expected.as_deref(), cur.actual.as_deref()) {
            (Some(exp), Some(act)) => compute_line_diff(exp, act),
            _ => Vec::new(),
        }
    }

    pub fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.open || !bounds.is_finite_positive() || !font.is_finite() {
            self.hits.write().clear();
            return;
        }
        let Some(cur) = self.current() else {
            self.hits.write().clear();
            return;
        };

        let mut hits = Vec::new();
        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.command_palette_bg)
                .with_border(theme.editor_error_foreground, 1.5)
                .with_corner_radius(3.0),
        );

        let header_h = 26.0f32.min(bounds.height());
        let header = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
        scene.push_finite_quad(
            Quad::new(header)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let btn_w = 22.0f32.min((header.width() * 0.1).max(0.0));
        let btn_h = (header_h - 6.0).max(0.0);
        let btn_y = header.min_y() + 3.0;
        let close_r = Rect::from_xywh(
            (header.max_x() - 6.0 - btn_w).max(header.min_x()),
            btn_y,
            btn_w,
            btn_h,
        );
        let next_r = Rect::from_xywh(
            (close_r.min_x() - 3.0 - btn_w).max(header.min_x()),
            btn_y,
            btn_w,
            btn_h,
        );
        let prev_r = Rect::from_xywh(
            (next_r.min_x() - 3.0 - btn_w).max(header.min_x()),
            btn_y,
            btn_w,
            btn_h,
        );

        let title = format!(
            "{}  ({}/{})",
            cur.test_label,
            self.current_index + 1,
            self.failures.len()
        );
        let title_w = (prev_r.min_x() - header.min_x() - 14.0).max(0.0);
        if title_w > 0.0 {
            scene.push_finite_text(GlyphRun::new(
                title,
                Point::new(header.min_x() + 8.0, header.min_y() + 4.0),
                Rect::from_xywh(header.min_x() + 8.0, header.min_y() + 2.0, title_w, header_h - 4.0),
                theme.editor_error_foreground,
                font.font_size * 0.85,
            ));
        }

        for (r, lbl, kind) in [
            (prev_r, "↑", PeekHit::Prev),
            (next_r, "↓", PeekHit::Next),
            (close_r, "×", PeekHit::Close),
        ] {
            if r.width() > 2.0 && r.height() > 2.0 {
                scene.push_finite_quad(
                    Quad::new(r)
                        .with_background(theme.tab_inactive_bg)
                        .with_corner_radius(2.0),
                );
                scene.push_finite_text(GlyphRun::new(
                    lbl.to_string(),
                    Point::new(r.min_x() + 6.0, r.min_y() + 2.0),
                    r,
                    theme.tab_active_fg,
                    font.font_size * 0.82,
                ));
                hits.push((r, kind));
            }
        }

        let body = Rect::from_xywh(
            bounds.min_x(),
            header.max_y(),
            bounds.width(),
            (bounds.height() - header_h).max(0.0),
        );
        scene.push_clip(body);
        let row_h = font.line_height.max(16.0);
        let text_size = font.font_size * 0.85;
        let mut y = body.min_y() + 6.0 - self.scroll_top.max(0.0);

        // Error message
        for msg_line in cur.message.lines() {
            if y + row_h >= body.min_y() && y <= body.max_y() {
                scene.push_finite_text(GlyphRun::new(
                    msg_line.to_string(),
                    Point::new(body.min_x() + 10.0, y),
                    Rect::from_xywh(
                        body.min_x() + 10.0,
                        y,
                        (body.width() - 20.0).max(0.0),
                        row_h,
                    ),
                    theme.editor_error_foreground,
                    text_size,
                ));
            }
            y += row_h;
        }

        // Expected vs Actual diff
        let diff_lines = self.current_diff_lines();
        if !diff_lines.is_empty() {
            y += 4.0;
            if y + row_h >= body.min_y() && y <= body.max_y() {
                scene.push_finite_text(GlyphRun::new(
                    "--- Expected / +++ Actual".to_string(),
                    Point::new(body.min_x() + 10.0, y),
                    Rect::from_xywh(
                        body.min_x() + 10.0,
                        y,
                        (body.width() - 20.0).max(0.0),
                        row_h,
                    ),
                    theme.tab_inactive_fg,
                    font.font_size * 0.78,
                ));
            }
            y += row_h;

            for dl in &diff_lines {
                if y + row_h >= body.min_y() && y <= body.max_y() {
                    let row_r = Rect::from_xywh(body.min_x() + 6.0, y, (body.width() - 12.0).max(0.0), row_h);
                    let (prefix, line_bg, word_bg, fg) = match dl.kind {
                        DiffLineKind::Context => (" ", None, None, theme.editor_foreground),
                        DiffLineKind::Removed => (
                            "-",
                            Some(Rgba::new(0.75, 0.18, 0.18, 0.22)),
                            Some(Rgba::new(0.88, 0.22, 0.22, 0.45)),
                            Rgba::rgb(0.96, 0.62, 0.62),
                        ),
                        DiffLineKind::Added => (
                            "+",
                            Some(Rgba::new(0.14, 0.68, 0.34, 0.22)),
                            Some(Rgba::new(0.18, 0.80, 0.42, 0.45)),
                            Rgba::rgb(0.60, 0.94, 0.68),
                        ),
                    };
                    if let Some(bg) = line_bg {
                        scene.push_finite_quad(Quad::new(row_r).with_background(bg));
                    }
                    let mut x = row_r.min_x() + 4.0;
                    let pw = font.text_width_sized(prefix, text_size);
                    scene.push_finite_text(GlyphRun::new(
                        prefix.to_string(),
                        Point::new(x, y),
                        row_r,
                        fg,
                        text_size,
                    ));
                    x += pw + 4.0;
                    for sp in &dl.word_spans {
                        let sw = font.text_width_sized(&sp.text, text_size);
                        if sp.changed {
                            if let Some(wbg) = word_bg {
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(x, y, sw.max(2.0), row_h))
                                        .with_background(wbg),
                                );
                            }
                        }
                        let rem_w = (row_r.max_x() - x).max(0.0);
                        if rem_w > 0.0 {
                            scene.push_finite_text(GlyphRun::new(
                                sp.text.clone(),
                                Point::new(x, y),
                                Rect::from_xywh(x, y, rem_w, row_h),
                                fg,
                                text_size,
                            ));
                        }
                        x += sw;
                    }
                }
                y += row_h;
            }
        }

        // Clickable stack trace frames
        if !cur.stack_frames.is_empty() {
            y += 6.0;
            if y + row_h >= body.min_y() && y <= body.max_y() {
                scene.push_finite_text(GlyphRun::new(
                    "Stack Trace:".to_string(),
                    Point::new(body.min_x() + 10.0, y),
                    Rect::from_xywh(
                        body.min_x() + 10.0,
                        y,
                        (body.width() - 20.0).max(0.0),
                        row_h,
                    ),
                    theme.sidebar_header_fg,
                    font.font_size * 0.78,
                ));
            }
            y += row_h;
            for (fi, frame) in cur.stack_frames.iter().enumerate() {
                if y + row_h >= body.min_y() && y <= body.max_y() {
                    let fr = Rect::from_xywh(
                        body.min_x() + 14.0,
                        y,
                        (body.width() - 24.0).max(0.0),
                        row_h,
                    )
                    .clamp_to_bounds(body);
                    let text = match (&frame.path, frame.line) {
                        (Some(p), Some(l)) => format!("{} ({}:{})", frame.label, p, l),
                        _ => frame.label.clone(),
                    };
                    scene.push_finite_text(
                        GlyphRun::new(
                            text,
                            Point::new(fr.min_x(), y),
                            fr,
                            Rgba::rgb(0.35, 0.68, 0.98),
                            font.font_size * 0.8,
                        )
                        .with_style(false, false, frame.path.is_some() || frame.uri.is_some()),
                    );
                    hits.push((fr, PeekHit::StackFrame(fi)));
                }
                y += row_h;
            }
        }

        scene.pop_clip();
        *self.hits.write() = hits;
    }

    pub fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.open || !bounds.is_finite_positive() {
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
                            PeekHit::Prev => {
                                self.prev_failure();
                            }
                            PeekHit::Next => {
                                self.next_failure();
                            }
                            PeekHit::Close => {
                                self.close();
                            }
                            PeekHit::StackFrame(idx) => {
                                if let Some(frame) =
                                    self.current().and_then(|c| c.stack_frames.get(idx)).cloned()
                                {
                                    self.last_action = Some(TestPeekAction::OpenStackFrame(frame));
                                }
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
                self.scroll_top = (self.scroll_top - s.delta_y).max(0.0);
                EventResult::Consumed
            }
            InputEvent::KeyDown(k) => match k.key {
                KeyCode::Escape => {
                    self.close();
                    EventResult::Consumed
                }
                KeyCode::F8 => {
                    if k.modifiers.shift {
                        self.prev_failure();
                    } else {
                        self.next_failure();
                    }
                    EventResult::Consumed
                }
                _ => EventResult::Ignored,
            },
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_line_and_word_diff_expected_vs_actual() {
        let diff = compute_line_diff("alpha\nhello world\nomega", "alpha\nhello rust\nomega");
        assert_eq!(diff.len(), 4);
        assert_eq!(diff[0].kind, DiffLineKind::Context);
        assert_eq!(diff[1].kind, DiffLineKind::Removed);
        assert_eq!(diff[2].kind, DiffLineKind::Added);
        assert_eq!(diff[3].kind, DiffLineKind::Context);
        assert!(diff[1]
            .word_spans
            .iter()
            .any(|s| s.text == "world" && s.changed));
        assert!(diff[2]
            .word_spans
            .iter()
            .any(|s| s.text == "rust" && s.changed));
    }
}
