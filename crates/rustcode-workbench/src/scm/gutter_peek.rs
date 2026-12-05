//! Inline Editor Gutter Diff Peek widget model (`GutterDiffPeekView`).
//!
//! Displays deleted/original lines inline with word-level diff highlights powered by
//! `rustcode_editor::diff::compute_word_diff`, plus `Stage Hunk`, `Revert Hunk`,
//! `Prev Change`, `Next Change`, and `Close` buttons — ready to wire directly into
//! `EditorView` gutter clicks in Wave 3.

use parking_lot::Mutex;
use rustcode_editor::diff::{compute_word_diff, WordSpan};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_protocols::git::{GitBackend, GitError, GitGutterChange, GitGutterChangeKind};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GutterDiffPeekAction {
    StageHunk { path: PathBuf, hunk_index: usize },
    RevertHunk { path: PathBuf, hunk_index: usize },
    NextChange { active_index: usize },
    PrevChange { active_index: usize },
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GutterPeekDiffLine {
    pub is_deleted: bool,
    pub line_number: usize,
    pub text: String,
    pub highlight_spans: Vec<(usize, usize)>, // (utf16_start, utf16_end)
}

#[derive(Debug, Default)]
struct GutterPeekLayout {
    stage_btn: Option<Rect>,
    revert_btn: Option<Rect>,
    prev_btn: Option<Rect>,
    next_btn: Option<Rect>,
    close_btn: Option<Rect>,
}

pub struct GutterDiffPeekView {
    pub is_open: bool,
    pub file_path: PathBuf,
    pub changes: Vec<GitGutterChange>,
    pub active_index: usize,
    pub scroll_top: f32,
    pub last_action: Option<GutterDiffPeekAction>,
    layout: Mutex<GutterPeekLayout>,
}

impl Default for GutterDiffPeekView {
    fn default() -> Self {
        Self::new()
    }
}

impl GutterDiffPeekView {
    pub const HEADER_HEIGHT: f32 = 28.0;
    pub const ROW_HEIGHT: f32 = 18.0;

    pub fn new() -> Self {
        Self {
            is_open: false,
            file_path: PathBuf::new(),
            changes: Vec::new(),
            active_index: 0,
            scroll_top: 0.0,
            last_action: None,
            layout: Mutex::new(GutterPeekLayout::default()),
        }
    }

    pub fn open_for_changes(
        &mut self,
        file_path: PathBuf,
        changes: Vec<GitGutterChange>,
        active_index: usize,
    ) {
        self.file_path = file_path;
        self.changes = changes;
        self.active_index = active_index.min(self.changes.len().saturating_sub(1));
        self.scroll_top = 0.0;
        self.last_action = None;
        self.is_open = !self.changes.is_empty();
    }

    /// Populate and open the gutter diff peek from a live [`GitBackend`] at `cursor_line_1based`.
    pub fn open_from_backend(
        &mut self,
        backend: &dyn GitBackend,
        path: &Path,
        cursor_line_1based: usize,
    ) -> Result<bool, GitError> {
        let changes = backend.gutter_diff(path)?;
        if changes.is_empty() {
            self.close();
            return Ok(false);
        }
        let idx = changes
            .iter()
            .position(|c| cursor_line_1based >= c.start_line && cursor_line_1based <= c.end_line)
            .or_else(|| {
                changes
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, c)| c.start_line.abs_diff(cursor_line_1based))
                    .map(|(i, _)| i)
            })
            .unwrap_or(0);
        self.open_for_changes(path.to_path_buf(), changes, idx);
        Ok(true)
    }

    pub fn close(&mut self) {
        self.is_open = false;
        self.scroll_top = 0.0;
    }

    pub fn active_change(&self) -> Option<&GitGutterChange> {
        self.changes.get(self.active_index)
    }

    pub fn next_change(&mut self) -> bool {
        if self.changes.is_empty() {
            return false;
        }
        self.active_index = (self.active_index + 1) % self.changes.len();
        self.scroll_top = 0.0;
        self.last_action = Some(GutterDiffPeekAction::NextChange {
            active_index: self.active_index,
        });
        true
    }

    pub fn prev_change(&mut self) -> bool {
        if self.changes.is_empty() {
            return false;
        }
        self.active_index = if self.active_index == 0 {
            self.changes.len() - 1
        } else {
            self.active_index - 1
        };
        self.scroll_top = 0.0;
        self.last_action = Some(GutterDiffPeekAction::PrevChange {
            active_index: self.active_index,
        });
        true
    }

    /// Stage the currently focused hunk directly through `backend.stage_hunk`.
    pub fn stage_active_hunk(&mut self, backend: &dyn GitBackend) -> Result<(), GitError> {
        if self.changes.is_empty() {
            return Ok(());
        }
        let idx = self.active_index;
        backend.stage_hunk(&self.file_path, idx)?;
        self.last_action = Some(GutterDiffPeekAction::StageHunk {
            path: self.file_path.clone(),
            hunk_index: idx,
        });
        // Refresh remaining changes after staging
        if let Ok(remaining) = backend.gutter_diff(&self.file_path) {
            if remaining.is_empty() {
                self.close();
            } else {
                self.changes = remaining;
                self.active_index = self.active_index.min(self.changes.len() - 1);
            }
        }
        Ok(())
    }

    /// Computes reverted working document text by replacing the active change's `new_lines`
    /// back with its `old_lines` while preserving line endings.
    pub fn revert_active_hunk_in_text(&self, working_text: &str) -> Option<String> {
        let change = self.active_change()?;
        let eol = if working_text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let trailing_nl = working_text.ends_with('\n');
        let mut lines: Vec<String> = working_text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect();
        if trailing_nl && lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }

        match change.kind {
            GitGutterChangeKind::Deleted => {
                let insert_at = change.start_line.min(lines.len());
                lines.splice(insert_at..insert_at, change.old_lines.iter().cloned());
            }
            GitGutterChangeKind::Added => {
                let s = change.start_line.saturating_sub(1).min(lines.len());
                let e = change.end_line.min(lines.len()).max(s);
                lines.drain(s..e);
            }
            GitGutterChangeKind::Modified => {
                let s = change.start_line.saturating_sub(1).min(lines.len());
                let e = change.end_line.min(lines.len()).max(s);
                lines.splice(s..e, change.old_lines.iter().cloned());
            }
        }

        let mut out = lines.join(eol);
        if trailing_nl && !out.is_empty() {
            out.push_str(eol);
        }
        Some(out)
    }

    /// Build inline diff rows (original/deleted lines + modified/added lines with word-level spans).
    pub fn diff_preview_lines(&self) -> Vec<GutterPeekDiffLine> {
        let Some(change) = self.active_change() else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let paired_count = change.old_lines.len().min(change.new_lines.len());

        // Compute per-line word diffs for paired modified lines
        let mut word_diffs: Vec<Vec<WordSpan>> = Vec::with_capacity(paired_count);
        for i in 0..paired_count {
            word_diffs.push(compute_word_diff(&change.old_lines[i], &change.new_lines[i]));
        }

        for (i, old_line) in change.old_lines.iter().enumerate() {
            let spans = word_diffs
                .get(i)
                .map(|ws| {
                    ws.iter()
                        .filter(|s| s.orig_end > s.orig_start)
                        .map(|s| (s.orig_start, s.orig_end))
                        .collect()
                })
                .unwrap_or_default();
            rows.push(GutterPeekDiffLine {
                is_deleted: true,
                line_number: change.old_start_line + i,
                text: old_line.clone(),
                highlight_spans: spans,
            });
        }
        for (i, new_line) in change.new_lines.iter().enumerate() {
            let spans = word_diffs
                .get(i)
                .map(|ws| {
                    ws.iter()
                        .filter(|s| s.mod_end > s.mod_start)
                        .map(|s| (s.mod_start, s.mod_end))
                        .collect()
                })
                .unwrap_or_default();
            rows.push(GutterPeekDiffLine {
                is_deleted: false,
                line_number: change.start_line.max(1) + i,
                text: new_line.clone(),
                highlight_spans: spans,
            });
        }
        rows
    }
}

fn utf16_to_byte_offset(s: &str, utf16_col: usize) -> usize {
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= utf16_col {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

impl View for GutterDiffPeekView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_open || !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }

        scene.push_finite_shadow(Shadow {
            bounds,
            offset: Point::new(0.0, 3.0),
            blur: 8.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.38),
        });
        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.editor_background)
                .with_border_edges(theme.activity_bar_active_border, Edges::symmetric(2.0, 1.0)),
        );

        let header = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y(),
            bounds.width(),
            Self::HEADER_HEIGHT.min(bounds.height()),
        );
        scene.push_finite_quad(
            Quad::new(header)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let fname = self
            .file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("diff");
        let title = format!(
            "Change {} of {} — {}",
            self.active_index + 1,
            self.changes.len().max(1),
            fname
        );
        scene.push_finite_text(
            GlyphRun::new(
                title,
                Point::new(header.min_x() + 10.0, header.min_y() + 6.0),
                Rect::from_xywh(
                    header.min_x() + 10.0,
                    header.min_y() + 4.0,
                    (header.width() - 280.0).max(40.0),
                    header.height(),
                ),
                theme.editor_foreground,
                font.font_size * 0.85,
            )
            .with_font_metrics(font),
        );

        // Toolbar buttons right-to-left: [×] [▼] [▲] [Revert Hunk] [Stage Hunk]
        let btn_y = header.min_y() + 4.0;
        let btn_h = (header.height() - 8.0).max(14.0);
        let mut bx = header.max_x() - 6.0;

        let mut draw_btn = |label: &str, w: f32, bg: Rgba| -> Rect {
            bx -= w;
            let r = Rect::from_xywh(bx, btn_y, w, btn_h);
            if r.is_finite_positive() {
                scene.push_finite_quad(
                    Quad::new(r)
                        .with_background(bg)
                        .with_border_edges(theme.panel_border, Edges::all(1.0))
                        .with_corner_radius(3.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        label.to_string(),
                        Point::new(r.min_x() + 5.0, r.min_y() + 2.0),
                        r,
                        theme.editor_foreground,
                        font.font_size * 0.78,
                    )
                    .with_font_metrics(font),
                );
            }
            bx -= 4.0;
            r
        };

        let close_btn = draw_btn("×", 22.0, theme.activity_bar_bg);
        let next_btn = draw_btn("▼", 22.0, theme.activity_bar_bg);
        let prev_btn = draw_btn("▲", 22.0, theme.activity_bar_bg);
        let revert_btn = draw_btn("Revert Hunk", 82.0, Rgba::new(0.48, 0.20, 0.20, 0.85));
        let stage_btn = draw_btn("Stage Hunk", 76.0, Rgba::new(0.16, 0.48, 0.30, 0.85));

        {
            let mut l = self.layout.lock();
            l.stage_btn = Some(stage_btn);
            l.revert_btn = Some(revert_btn);
            l.prev_btn = Some(prev_btn);
            l.next_btn = Some(next_btn);
            l.close_btn = Some(close_btn);
        }

        // Inline word-level diff rows
        let body_y = bounds.min_y() + header.height();
        let body_h = (bounds.height() - header.height()).max(0.0);
        let body_rect = Rect::from_xywh(bounds.min_x(), body_y, bounds.width(), body_h);
        if !body_rect.is_finite_positive() {
            return;
        }
        let rows = self.diff_preview_lines();
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let font_size = font.font_size * 0.85;

        scene.push_clip(body_rect);
        for (i, row) in rows.iter().enumerate() {
            let ry = body_y + i as f32 * Self::ROW_HEIGHT - safe_scroll;
            if ry + Self::ROW_HEIGHT < body_y || ry > body_rect.max_y() {
                continue;
            }
            let rrect = Rect::from_xywh(bounds.min_x(), ry, bounds.width(), Self::ROW_HEIGHT);
            let (line_bg, word_bg, marker) = if row.is_deleted {
                (
                    Rgba::new(0.55, 0.14, 0.14, 0.24),
                    Rgba::new(0.86, 0.22, 0.22, 0.48),
                    "-",
                )
            } else {
                (
                    Rgba::new(0.14, 0.48, 0.22, 0.24),
                    Rgba::new(0.22, 0.72, 0.34, 0.48),
                    "+",
                )
            };
            scene.push_finite_quad(Quad::new(rrect).with_background(line_bg));

            let prefix = format!("{:>4} {} ", row.line_number, marker);
            let prefix_w = font.text_width_sized(&prefix, font_size);
            let text_x = bounds.min_x() + 6.0 + prefix_w;

            scene.push_finite_text(
                GlyphRun::new(
                    prefix,
                    Point::new(bounds.min_x() + 6.0, ry + 1.0),
                    rrect,
                    theme.editor_line_number,
                    font_size,
                )
                .with_font_metrics(font),
            );

            for &(u16_s, u16_e) in &row.highlight_spans {
                if u16_e <= u16_s {
                    continue;
                }
                let bs = utf16_to_byte_offset(&row.text, u16_s);
                let be = utf16_to_byte_offset(&row.text, u16_e);
                if be > bs {
                    let x0 = text_x + font.text_width_sized(&row.text[..bs], font_size);
                    let x1 = text_x + font.text_width_sized(&row.text[..be], font_size);
                    let hl = Rect::from_xywh(x0, ry + 1.0, (x1 - x0).max(2.0), Self::ROW_HEIGHT - 2.0)
                        .clamp_to_bounds(rrect);
                    if hl.is_finite_positive() {
                        scene.push_finite_quad(Quad::new(hl).with_background(word_bg));
                    }
                }
            }

            scene.push_finite_text(
                GlyphRun::new(
                    row.text.clone(),
                    Point::new(text_x, ry + 1.0),
                    rrect,
                    theme.editor_foreground,
                    font_size,
                )
                .with_font_metrics(font),
            );
        }
        scene.pop_clip();
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.is_open || !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let l = self.layout.lock();
                let (stage_hit, revert_hit, prev_hit, next_hit, close_hit) = (
                    l.stage_btn.is_some_and(|r| r.contains(mouse.position)),
                    l.revert_btn.is_some_and(|r| r.contains(mouse.position)),
                    l.prev_btn.is_some_and(|r| r.contains(mouse.position)),
                    l.next_btn.is_some_and(|r| r.contains(mouse.position)),
                    l.close_btn.is_some_and(|r| r.contains(mouse.position)),
                );
                drop(l);

                if close_hit {
                    self.last_action = Some(GutterDiffPeekAction::Close);
                    self.close();
                } else if next_hit {
                    self.next_change();
                } else if prev_hit {
                    self.prev_change();
                } else if stage_hit {
                    self.last_action = Some(GutterDiffPeekAction::StageHunk {
                        path: self.file_path.clone(),
                        hunk_index: self.active_index,
                    });
                } else if revert_hit {
                    self.last_action = Some(GutterDiffPeekAction::RevertHunk {
                        path: self.file_path.clone(),
                        hunk_index: self.active_index,
                    });
                }
                EventResult::Consumed
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !scroll.delta_y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let next = (self.scroll_top - scroll.delta_y).max(0.0);
                if next.is_finite() {
                    self.scroll_top = next;
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => match key.key {
                KeyCode::Escape => {
                    self.last_action = Some(GutterDiffPeekAction::Close);
                    self.close();
                    EventResult::Consumed
                }
                KeyCode::F7 => {
                    if key.modifiers.shift {
                        self.prev_change();
                    } else {
                        self.next_change();
                    }
                    EventResult::Consumed
                }
                _ => EventResult::Ignored,
            },
            _ => EventResult::Ignored,
        }
    }
}
