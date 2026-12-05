//! Live interactive `.code-search` Search Editor document model and GPUI view.
//!
//! Parses and serializes VS Code `.code-search` files (`# Query:`, `# Flags:`, `# Including:`,
//! `# Excluding:`, `# ContextLines:`), re-runs live queries across workspace folders + open
//! buffers, and maps every rendered result/context line back to its source `(file, line, col)`
//! for clickable navigation.

use crate::search::engine::{
    parse_glob_list, try_search_text_with_open_buffers, OpenEditorBuffer, SearchQuery,
    SearchResults,
};
use crate::text_input::{TextInputRenderStyle, TextInputState};
use crate::workspace::WorkspaceFolder;
use parking_lot::RwLock;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, View, WorkbenchThemeStyles,
};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

pub const SEARCH_EDITOR_EXTENSION: &str = ".code-search";
pub const SEARCH_EDITOR_URI_PREFIX: &str = "search-editor:";

/// Parsed `# Flags:` directive options in a `.code-search` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchEditorFlags {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub is_regex: bool,
    pub ignore_exclude_settings: bool,
    pub only_open_editors: bool,
}

impl SearchEditorFlags {
    pub fn parse(raw: &str) -> Self {
        let mut flags = Self::default();
        for tok in raw.split(|c: char| c.is_whitespace() || c == ',') {
            let t = tok.trim();
            if t.eq_ignore_ascii_case("CaseSensitive") {
                flags.case_sensitive = true;
            } else if t.eq_ignore_ascii_case("WordMatch") {
                flags.whole_word = true;
            } else if t.eq_ignore_ascii_case("RegExp") {
                flags.is_regex = true;
            } else if t.eq_ignore_ascii_case("IgnoreExcludeSettings") {
                flags.ignore_exclude_settings = true;
            } else if t.eq_ignore_ascii_case("OnlyOpenEditors") {
                flags.only_open_editors = true;
            }
        }
        flags
    }

    pub fn format(&self) -> String {
        let mut parts = Vec::new();
        if self.case_sensitive {
            parts.push("CaseSensitive");
        }
        if self.whole_word {
            parts.push("WordMatch");
        }
        if self.is_regex {
            parts.push("RegExp");
        }
        if self.ignore_exclude_settings {
            parts.push("IgnoreExcludeSettings");
        }
        if self.only_open_editors {
            parts.push("OnlyOpenEditors");
        }
        parts.join(" ")
    }
}

/// Clickable navigation target for a line in a `.code-search` Search Editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchEditorResultTarget {
    pub file_path: PathBuf,
    pub line_1based: usize,
    pub col_0based: usize,
    pub is_match: bool,
}

/// Interactive `.code-search` document model.
#[derive(Debug, Clone, Default)]
pub struct SearchEditorDocument {
    pub query: String,
    pub flags: SearchEditorFlags,
    pub including: String,
    pub excluding: String,
    pub context_lines: usize,
    pub results: SearchResults,
    pub last_error: Option<String>,
    /// 1-based line number inside serialized `.code-search` text -> navigation target.
    pub result_line_map: HashMap<usize, SearchEditorResultTarget>,
}

impl SearchEditorDocument {
    /// Parse a `.code-search` text document's header directives (`# Query:`, `# Flags:`,
    /// `# ContextLines:`, `# Including:`, `# Excluding:`).
    pub fn parse(text: &str) -> Self {
        let mut doc = Self::default();
        for raw_line in text.lines() {
            let trimmed = raw_line.trim_end_matches('\r');
            let Some(directive) = trimmed.strip_prefix('#') else {
                // Stop scanning headers once the blank line / body starts
                if trimmed.trim().is_empty() {
                    break;
                }
                continue;
            };
            let directive = directive.trim_start();
            let Some((key, value)) = directive.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key.eq_ignore_ascii_case("Query") {
                // Unescape `\n` for multiline query serialization
                doc.query = value.replace("\\n", "\n");
            } else if key.eq_ignore_ascii_case("Flags") {
                doc.flags = SearchEditorFlags::parse(value);
            } else if key.eq_ignore_ascii_case("Including") {
                doc.including = value.to_string();
            } else if key.eq_ignore_ascii_case("Excluding") {
                doc.excluding = value.to_string();
            } else if key.eq_ignore_ascii_case("ContextLines") {
                if let Ok(n) = value.parse::<usize>() {
                    doc.context_lines = n.min(50);
                }
            }
        }
        doc
    }

    /// Build a [`SearchQuery`] from this `.code-search` document's headers and optional config.
    pub fn to_search_query(
        &self,
        config: Option<&ConfigurationService>,
        resource: Option<&Path>,
    ) -> SearchQuery {
        let mut query = SearchQuery {
            query: self.query.clone(),
            is_regex: self.flags.is_regex,
            match_case: self.flags.case_sensitive,
            match_whole_word: self.flags.whole_word,
            files_to_include: parse_glob_list(&self.including),
            files_to_exclude: parse_glob_list(&self.excluding),
            context_lines_before: self.context_lines,
            context_lines_after: self.context_lines,
            only_open_editors: self.flags.only_open_editors,
            use_exclude_settings: !self.flags.ignore_exclude_settings,
            ..Default::default()
        };
        if let Some(cfg) = config {
            if !self.flags.ignore_exclude_settings {
                let (mut cfg_excludes, use_ignore) =
                    crate::search::engine::resolve_search_config_excludes(cfg, resource);
                query.use_gitignore = use_ignore;
                for pat in parse_glob_list(&self.excluding) {
                    if !cfg_excludes.contains(&pat) {
                        cfg_excludes.push(pat);
                    }
                }
                query.files_to_exclude = cfg_excludes;
            }
        }
        query
    }

    /// Re-run the live search query against workspace folders and open buffers, updating
    /// `self.results` and rebuilding `self.result_line_map`.
    pub fn execute(
        &mut self,
        folders: &[WorkspaceFolder],
        open_buffers: &[OpenEditorBuffer],
        config: Option<&ConfigurationService>,
    ) -> Result<(), String> {
        let resource = folders.first().map(|f| f.path.as_path());
        let query = self.to_search_query(config, resource);
        match try_search_text_with_open_buffers(folders, &query, open_buffers, None) {
            Ok(results) => {
                self.results = results;
                self.last_error = None;
                let (_, line_map) = self.render_text();
                self.result_line_map = line_map;
                Ok(())
            }
            Err(err) => {
                self.results = SearchResults::default();
                self.last_error = Some(err.clone());
                self.result_line_map.clear();
                Err(err)
            }
        }
    }

    /// Render the full `.code-search` document text and clickable 1-based line target map.
    pub fn render_text(&self) -> (String, HashMap<usize, SearchEditorResultTarget>) {
        let mut lines: Vec<String> = Vec::new();
        let mut line_map: HashMap<usize, SearchEditorResultTarget> = HashMap::new();

        lines.push(format!("# Query: {}", self.query.replace('\n', "\\n")));
        lines.push(format!("# Flags: {}", self.flags.format()));
        lines.push(format!("# ContextLines: {}", self.context_lines));
        lines.push(format!("# Including: {}", self.including));
        lines.push(format!("# Excluding: {}", self.excluding));
        lines.push(String::new());

        if let Some(err) = &self.last_error {
            lines.push(format!("Error: {err}"));
            return (lines.join("\n") + "\n", line_map);
        }

        let total = self.results.total_matches;
        let file_count = self.results.file_results.len();
        let res_word = if total == 1 { "result" } else { "results" };
        let file_word = if file_count == 1 { "file" } else { "files" };
        lines.push(format!("{total} {res_word} - {file_count} {file_word}"));

        for file_res in &self.results.file_results {
            lines.push(String::new());
            let rel_display = file_res.relative_path.to_string_lossy().replace('\\', "/");
            let header_line_1based = lines.len() + 1;
            lines.push(format!("{rel_display}:"));
            if let Some(first_m) = file_res.matches.first() {
                line_map.insert(
                    header_line_1based,
                    SearchEditorResultTarget {
                        file_path: file_res.file_path.clone(),
                        line_1based: first_m.line_number,
                        col_0based: first_m.start_col,
                        is_match: false,
                    },
                );
            }

            // Merge matches and context lines in ascending line order without duplicating lines
            // (marking lines that contain matches with `:` and pure context lines with ` `).
            #[derive(Clone)]
            struct RenderedSourceLine {
                content: String,
                is_match: bool,
                col: usize,
            }
            let mut per_line: BTreeMap<usize, RenderedSourceLine> = BTreeMap::new();
            for m in &file_res.matches {
                for (ctx_ln, ctx_text) in &m.context_before {
                    per_line.entry(*ctx_ln).or_insert_with(|| RenderedSourceLine {
                        content: ctx_text.clone(),
                        is_match: false,
                        col: 0,
                    });
                }
                for (offset, sub_line) in m.line_content.split('\n').enumerate() {
                    let ln = m.line_number + offset;
                    let col = if offset == 0 { m.start_col } else { 0 };
                    per_line
                        .entry(ln)
                        .and_modify(|e| {
                            e.is_match = true;
                            if offset == 0 {
                                e.col = col;
                            }
                        })
                        .or_insert_with(|| RenderedSourceLine {
                            content: sub_line.trim_end_matches('\r').to_string(),
                            is_match: true,
                            col,
                        });
                }
                for (ctx_ln, ctx_text) in &m.context_after {
                    per_line.entry(*ctx_ln).or_insert_with(|| RenderedSourceLine {
                        content: ctx_text.clone(),
                        is_match: false,
                        col: 0,
                    });
                }
            }

            let max_ln = per_line.keys().next_back().copied().unwrap_or(1);
            let num_w = max_ln.to_string().len().max(2);
            let mut prev_ln: Option<usize> = None;

            for (ln, info) in per_line {
                if let Some(prev) = prev_ln {
                    if ln > prev + 1 {
                        lines.push(String::new());
                    }
                }
                let editor_line_1based = lines.len() + 1;
                let sep = if info.is_match { ':' } else { ' ' };
                lines.push(format!("  {ln:>num_w$}{sep} {}", info.content));
                line_map.insert(
                    editor_line_1based,
                    SearchEditorResultTarget {
                        file_path: file_res.file_path.clone(),
                        line_1based: ln,
                        col_0based: info.col,
                        is_match: info.is_match,
                    },
                );
                prev_ln = Some(ln);
            }
        }

        (lines.join("\n") + "\n", line_map)
    }

    /// Serialize this document and refresh `self.result_line_map` in place.
    pub fn serialize(&mut self) -> String {
        let (text, map) = self.render_text();
        self.result_line_map = map;
        text
    }

    /// Resolve a clicked 1-based line inside the serialized `.code-search` document.
    pub fn target_at_line(&self, editor_line_1based: usize) -> Option<&SearchEditorResultTarget> {
        self.result_line_map.get(&editor_line_1based)
    }
}

/// Actions emitted by [`SearchEditorView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchEditorAction {
    OpenResult {
        path: PathBuf,
        line: usize,
        col: usize,
    },
    ReRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchEditorFocus {
    Query,
    Including,
    Excluding,
    Results,
}

#[derive(Debug, Clone, PartialEq)]
enum SearchEditorHit {
    QueryBox(Rect),
    IncludeBox(Rect),
    ExcludeBox(Rect),
    ToggleCase(Rect),
    ToggleWord(Rect),
    ToggleRegex(Rect),
    ContextMinus(Rect),
    ContextPlus(Rect),
    ReRunBtn(Rect),
    ResultLine {
        rect: Rect,
        editor_line_1based: usize,
    },
}

/// Live interactive GPUI view for a `.code-search` Search Editor tab.
pub struct SearchEditorView {
    pub doc: SearchEditorDocument,
    pub focus: SearchEditorFocus,
    pub scroll_top: f32,
    pub selected_line: Option<usize>,
    pub last_action: Option<SearchEditorAction>,
    query_input: TextInputState,
    include_input: TextInputState,
    exclude_input: TextInputState,
    hits: RwLock<Vec<SearchEditorHit>>,
    last_font: RwLock<FontMetrics>,
}

impl Default for SearchEditorView {
    fn default() -> Self {
        Self::new(SearchEditorDocument::default())
    }
}

impl SearchEditorView {
    pub fn new(doc: SearchEditorDocument) -> Self {
        let mut query_input = TextInputState::new();
        query_input.reset_to_end(&doc.query);
        let mut include_input = TextInputState::new();
        include_input.reset_to_end(&doc.including);
        let mut exclude_input = TextInputState::new();
        exclude_input.reset_to_end(&doc.excluding);
        Self {
            doc,
            focus: SearchEditorFocus::Query,
            scroll_top: 0.0,
            selected_line: None,
            last_action: None,
            query_input,
            include_input,
            exclude_input,
            hits: RwLock::new(Vec::new()),
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    pub fn take_last_action(&mut self) -> Option<SearchEditorAction> {
        self.last_action.take()
    }

    /// Re-run the live search query directly against workspace folders and open buffers.
    pub fn execute(
        &mut self,
        folders: &[WorkspaceFolder],
        open_buffers: &[OpenEditorBuffer],
        config: Option<&ConfigurationService>,
    ) -> Result<(), String> {
        self.scroll_top = 0.0;
        self.doc.execute(folders, open_buffers, config)
    }

    fn header_height() -> f32 {
        92.0
    }
}

impl View for SearchEditorView {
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
        let mut hits = Vec::new();

        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let pad = 12.0;
        let header_h = Self::header_height().min(bounds.height());
        let header_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let inner_w = (bounds.width() - pad * 2.0).max(80.0);
        let y0 = bounds.min_y() + 8.0;

        // Row 1: Query box + Aa / ab / .* + ContextLines -/+ + Search button
        let btn_h = 24.0;
        let controls_w = 240.0f32.min(inner_w * 0.55);
        let query_w = (inner_w - controls_w - 8.0).max(60.0);
        let query_rect = Rect::from_xywh(bounds.min_x() + pad, y0, query_w, btn_h);
        let q_focused = self.focus == SearchEditorFocus::Query;
        scene.push_finite_quad(
            Quad::new(query_rect)
                .with_background(theme.widgets.input_bg)
                .with_border(
                    if q_focused {
                        theme.focus_outline_color()
                    } else {
                        theme.widgets.input_border
                    },
                    1.0,
                )
                .with_corner_radius(3.0),
        );
        self.query_input.render(
            &self.doc.query,
            Rect::from_xywh(
                query_rect.min_x() + 6.0,
                query_rect.min_y() + 1.0,
                (query_rect.width() - 12.0).max(0.0),
                (query_rect.height() - 2.0).max(0.0),
            ),
            font,
            &TextInputRenderStyle {
                placeholder: "Search query...",
                font_size: font.font_size * 0.9,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: Rgba::white(),
                caret_color: theme.editor_cursor,
                focused: q_focused,
                caret_visible: true,
            },
            scene,
        );
        hits.push(SearchEditorHit::QueryBox(query_rect));

        let mut cx = query_rect.max_x() + 6.0;
        let draw_chip = |scene: &mut Scene, cx: &mut f32, label: &str, active: bool, w: f32| -> Rect {
            let r = Rect::from_xywh(*cx, y0, w, btn_h);
            scene.push_finite_quad(
                Quad::new(r)
                    .with_background(if active {
                        theme.chrome.option_active_bg
                    } else {
                        theme.widgets.button_secondary_bg
                    })
                    .with_border(
                        if active {
                            theme.chrome.option_active_border
                        } else {
                            theme.panel_border
                        },
                        1.0,
                    )
                    .with_corner_radius(3.0),
            );
            let tw = font.text_width_sized(label, font.font_size * 0.85);
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(
                        r.min_x() + ((r.width() - tw) * 0.5).max(2.0),
                        r.min_y() + ((r.height() - font.line_height) * 0.5).max(0.0),
                    ),
                    r,
                    if active {
                        theme.chrome.option_active_fg
                    } else {
                        theme.editor_foreground
                    },
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
            *cx += w + 4.0;
            r
        };

        let case_r = draw_chip(scene, &mut cx, "Aa", self.doc.flags.case_sensitive, 28.0);
        let word_r = draw_chip(scene, &mut cx, "ab", self.doc.flags.whole_word, 28.0);
        let regex_r = draw_chip(scene, &mut cx, ".*", self.doc.flags.is_regex, 28.0);
        let ctx_minus = draw_chip(scene, &mut cx, "-", false, 22.0);
        let ctx_label = format!("Ctx:{}", self.doc.context_lines);
        let ctx_w = (font.text_width_sized(&ctx_label, font.font_size * 0.82) + 8.0).max(40.0);
        scene.push_finite_text(
            GlyphRun::new(
                ctx_label,
                Point::new(cx + 2.0, y0 + ((btn_h - font.line_height) * 0.5).max(0.0)),
                Rect::from_xywh(cx, y0, ctx_w, btn_h),
                theme.chrome.description_fg,
                font.font_size * 0.82,
            )
            .with_font_metrics(font),
        );
        cx += ctx_w + 2.0;
        let ctx_plus = draw_chip(scene, &mut cx, "+", false, 22.0);
        let rerun_r = draw_chip(scene, &mut cx, "Run", false, 38.0);

        hits.push(SearchEditorHit::ToggleCase(case_r));
        hits.push(SearchEditorHit::ToggleWord(word_r));
        hits.push(SearchEditorHit::ToggleRegex(regex_r));
        hits.push(SearchEditorHit::ContextMinus(ctx_minus));
        hits.push(SearchEditorHit::ContextPlus(ctx_plus));
        hits.push(SearchEditorHit::ReRunBtn(rerun_r));

        // Row 2: Including & Excluding inputs
        let y1 = y0 + btn_h + 8.0;
        let half_w = ((inner_w - 8.0) * 0.5).max(40.0);
        let inc_rect = Rect::from_xywh(bounds.min_x() + pad, y1, half_w, btn_h);
        let exc_rect = Rect::from_xywh(inc_rect.max_x() + 8.0, y1, half_w, btn_h);

        let inc_focused = self.focus == SearchEditorFocus::Including;
        scene.push_finite_quad(
            Quad::new(inc_rect)
                .with_background(theme.widgets.input_bg)
                .with_border(
                    if inc_focused {
                        theme.focus_outline_color()
                    } else {
                        theme.widgets.input_border
                    },
                    1.0,
                )
                .with_corner_radius(3.0),
        );
        self.include_input.render(
            &self.doc.including,
            Rect::from_xywh(
                inc_rect.min_x() + 6.0,
                inc_rect.min_y() + 1.0,
                (inc_rect.width() - 12.0).max(0.0),
                (inc_rect.height() - 2.0).max(0.0),
            ),
            font,
            &TextInputRenderStyle {
                placeholder: "files to include (e.g. src/**/*.rs)",
                font_size: font.font_size * 0.85,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: Rgba::white(),
                caret_color: theme.editor_cursor,
                focused: inc_focused,
                caret_visible: true,
            },
            scene,
        );
        hits.push(SearchEditorHit::IncludeBox(inc_rect));

        let exc_focused = self.focus == SearchEditorFocus::Excluding;
        scene.push_finite_quad(
            Quad::new(exc_rect)
                .with_background(theme.widgets.input_bg)
                .with_border(
                    if exc_focused {
                        theme.focus_outline_color()
                    } else {
                        theme.widgets.input_border
                    },
                    1.0,
                )
                .with_corner_radius(3.0),
        );
        self.exclude_input.render(
            &self.doc.excluding,
            Rect::from_xywh(
                exc_rect.min_x() + 6.0,
                exc_rect.min_y() + 1.0,
                (exc_rect.width() - 12.0).max(0.0),
                (exc_rect.height() - 2.0).max(0.0),
            ),
            font,
            &TextInputRenderStyle {
                placeholder: "files to exclude (e.g. dist/**)",
                font_size: font.font_size * 0.85,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: Rgba::white(),
                caret_color: theme.editor_cursor,
                focused: exc_focused,
                caret_visible: true,
            },
            scene,
        );
        hits.push(SearchEditorHit::ExcludeBox(exc_rect));

        // Body: rendered .code-search lines with clickable navigation
        let body_y = bounds.min_y() + header_h;
        let body_rect = Rect::from_xywh(
            bounds.min_x(),
            body_y,
            bounds.width(),
            (bounds.max_y() - body_y).max(0.0),
        );
        if body_rect.is_finite_positive() {
            scene.push_clip(body_rect);
            let (rendered_text, line_map) = self.doc.render_text();
            let all_lines: Vec<&str> = rendered_text.lines().collect();
            let row_h = (font.line_height + 4.0).max(18.0);
            let total_h = all_lines.len() as f32 * row_h;
            let max_scroll = (total_h - body_rect.height()).max(0.0);
            let scroll = self.scroll_top.clamp(0.0, max_scroll);

            for (idx, line_str) in all_lines.iter().enumerate() {
                let editor_line_1based = idx + 1;
                let ry = body_rect.min_y() + idx as f32 * row_h - scroll;
                if ry + row_h <= body_rect.min_y() {
                    continue;
                }
                if ry >= body_rect.max_y() {
                    break;
                }
                let row_rect = Rect::from_xywh(body_rect.min_x(), ry, body_rect.width(), row_h);
                let target = line_map.get(&editor_line_1based);
                if self.selected_line == Some(editor_line_1based) {
                    scene.push_finite_quad(
                        Quad::new(row_rect).with_background(theme.list_active_selection_bg),
                    );
                }
                let color = if line_str.starts_with('#') {
                    theme.chrome.description_fg
                } else if target.is_some_and(|t| t.is_match) {
                    theme.editor_foreground
                } else if target.is_some() && line_str.ends_with(':') {
                    theme.chrome.link_fg
                } else {
                    theme.tab_inactive_fg
                };
                scene.push_finite_text(
                    GlyphRun::new(
                        (*line_str).to_string(),
                        Point::new(
                            body_rect.min_x() + pad,
                            ry + ((row_h - font.line_height) * 0.5).max(0.0),
                        ),
                        row_rect,
                        color,
                        font.font_size * 0.92,
                    )
                    .with_font_metrics(font),
                );
                if target.is_some() {
                    hits.push(SearchEditorHit::ResultLine {
                        rect: row_rect,
                        editor_line_1based,
                    });
                }
            }
            theme.push_scrollbar(scene, body_rect, total_h, scroll);
            scene.pop_clip();
        }

        scene.pop_clip();
        *self.hits.write() = hits;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let hits = self.hits.read().clone();
                for hit in hits {
                    match hit {
                        SearchEditorHit::QueryBox(r) if r.contains(mouse.position) => {
                            self.focus = SearchEditorFocus::Query;
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::IncludeBox(r) if r.contains(mouse.position) => {
                            self.focus = SearchEditorFocus::Including;
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ExcludeBox(r) if r.contains(mouse.position) => {
                            self.focus = SearchEditorFocus::Excluding;
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ToggleCase(r) if r.contains(mouse.position) => {
                            self.doc.flags.case_sensitive = !self.doc.flags.case_sensitive;
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ToggleWord(r) if r.contains(mouse.position) => {
                            self.doc.flags.whole_word = !self.doc.flags.whole_word;
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ToggleRegex(r) if r.contains(mouse.position) => {
                            self.doc.flags.is_regex = !self.doc.flags.is_regex;
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ContextMinus(r) if r.contains(mouse.position) => {
                            self.doc.context_lines = self.doc.context_lines.saturating_sub(1);
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ContextPlus(r) if r.contains(mouse.position) => {
                            self.doc.context_lines = (self.doc.context_lines + 1).min(50);
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ReRunBtn(r) if r.contains(mouse.position) => {
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorHit::ResultLine {
                            rect,
                            editor_line_1based,
                        } if rect.contains(mouse.position) => {
                            self.focus = SearchEditorFocus::Results;
                            self.selected_line = Some(editor_line_1based);
                            let (_, map) = self.doc.render_text();
                            if let Some(target) = map.get(&editor_line_1based) {
                                self.last_action = Some(SearchEditorAction::OpenResult {
                                    path: target.file_path.clone(),
                                    line: target.line_1based,
                                    col: target.col_0based,
                                });
                            }
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) => {
                if key.key == KeyCode::Enter {
                    match self.focus {
                        SearchEditorFocus::Query
                        | SearchEditorFocus::Including
                        | SearchEditorFocus::Excluding => {
                            self.last_action = Some(SearchEditorAction::ReRun);
                            return EventResult::Consumed;
                        }
                        SearchEditorFocus::Results => {
                            if let Some(sel) = self.selected_line {
                                let (_, map) = self.doc.render_text();
                                if let Some(target) = map.get(&sel) {
                                    self.last_action = Some(SearchEditorAction::OpenResult {
                                        path: target.file_path.clone(),
                                        line: target.line_1based,
                                        col: target.col_0based,
                                    });
                                    return EventResult::Consumed;
                                }
                            }
                            return EventResult::Ignored;
                        }
                    }
                }
                let out = match self.focus {
                    SearchEditorFocus::Query => {
                        self.query_input.handle_key_down(&mut self.doc.query, key, None)
                    }
                    SearchEditorFocus::Including => {
                        self.include_input
                            .handle_key_down(&mut self.doc.including, key, None)
                    }
                    SearchEditorFocus::Excluding => {
                        self.exclude_input
                            .handle_key_down(&mut self.doc.excluding, key, None)
                    }
                    SearchEditorFocus::Results => return EventResult::Ignored,
                };
                if out.consumed {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ScrollWheel(scroll)
                if bounds.contains(scroll.position) && scroll.delta_y.is_finite() =>
            {
                let font = self.last_font.read().clone();
                let (rendered_text, _) = self.doc.render_text();
                let line_count = rendered_text.lines().count();
                let row_h = (font.line_height + 4.0).max(18.0);
                let body_h = (bounds.height() - Self::header_height()).max(0.0);
                let max_scroll = (line_count as f32 * row_h - body_h).max(0.0);
                self.scroll_top = (self.scroll_top - scroll.delta_y).clamp(0.0, max_scroll);
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::MouseEvent;

    #[test]
    fn test_code_search_parse_serialize_execute_and_click_navigation() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_code_search_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(temp_dir.join("src")).unwrap();
        let file = temp_dir.join("src/engine.rs");
        std::fs::write(
            &file,
            "fn before_line() {}\nfn target_symbol() {}\nfn after_line() {}\n",
        )
        .unwrap();

        let raw = concat!(
            "# Query: target_symbol\n",
            "# Flags: CaseSensitive WordMatch\n",
            "# ContextLines: 1\n",
            "# Including: src/**/*.rs\n",
            "# Excluding: dist/**\n",
        );
        let mut doc = SearchEditorDocument::parse(raw);
        assert_eq!(doc.query, "target_symbol");
        assert!(doc.flags.case_sensitive);
        assert!(doc.flags.whole_word);
        assert!(!doc.flags.is_regex);
        assert_eq!(doc.context_lines, 1);
        assert_eq!(doc.including, "src/**/*.rs");
        assert_eq!(doc.excluding, "dist/**");

        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), Some("Ws".into()), 0)];
        doc.execute(&folders, &[], None).unwrap();
        assert_eq!(doc.results.total_matches, 1);

        let serialized = doc.serialize();
        assert!(serialized.contains("# Query: target_symbol"));
        assert!(serialized.contains("# Flags: CaseSensitive WordMatch"));
        assert!(serialized.contains("# ContextLines: 1"));
        assert!(serialized.contains("1 result - 1 file"));
        assert!(serialized.contains("1  fn before_line()"));
        assert!(serialized.contains("2: fn target_symbol()"));
        assert!(serialized.contains("3  fn after_line()"));

        // Round-trip re-parse preserves all headers
        let reparsed = SearchEditorDocument::parse(&serialized);
        assert_eq!(reparsed.query, doc.query);
        assert_eq!(reparsed.flags, doc.flags);
        assert_eq!(reparsed.context_lines, doc.context_lines);
        assert_eq!(reparsed.including, doc.including);
        assert_eq!(reparsed.excluding, doc.excluding);

        // Clickable target resolution via SearchEditorView
        let match_editor_line = serialized
            .lines()
            .enumerate()
            .find_map(|(i, l)| l.contains("2: fn target_symbol()").then_some(i + 1))
            .expect("match line in serialized output");
        let target = doc.target_at_line(match_editor_line).unwrap();
        assert_eq!(target.file_path, file);
        assert_eq!(target.line_1based, 2);
        assert_eq!(target.col_0based, 3);
        assert!(target.is_match);

        let mut view = SearchEditorView::new(doc);
        let bounds = Rect::from_xywh(0.0, 0.0, 760.0, 500.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("target_symbol"));

        let hit_rect = view
            .hits
            .read()
            .iter()
            .find_map(|h| match h {
                SearchEditorHit::ResultLine {
                    rect,
                    editor_line_1based,
                } if *editor_line_1based == match_editor_line => Some(*rect),
                _ => None,
            })
            .expect("clickable result line hit rect");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(hit_rect.min_x() + 10.0, hit_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.take_last_action(),
            Some(SearchEditorAction::OpenResult {
                path: file,
                line: 2,
                col: 3,
            })
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
