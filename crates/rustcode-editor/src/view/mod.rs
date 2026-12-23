//! GPUI EditorView component rendering text lines, line numbers, cursor, selections, and routing input.

pub mod brackets;
mod commands;
pub mod comments;
pub mod context_menu;
pub mod decorations;
pub mod lsp_widgets;
pub mod minimap;
pub mod sticky_scroll;

pub use brackets::{
    compute_visible_brackets, compute_visible_brackets_with_cursor, ActiveBracketGuide,
    BracketAnalysis, BracketColorConfig, BracketGuide, BracketSpan, HorizontalBracketGuide,
};
pub use comments::{comment_config_for_language, CommentConfig};
pub use context_menu::{ContextMenuAction, ContextMenuItem, EditorContextMenu};
pub use decorations::{
    DecorationAttachmentStyle, DecorationTypeOptions, EditorCommentThread, EditorDecorationItem,
};
pub use lsp_widgets::{
    codelens_vertical_offset_for_line, compute_codelens_view_zones, hit_test_codelens,
    hit_test_codelens_above_line, parse_markdown_hover, render_codelens_view_zone_above_line,
    render_inline_annotations, render_inline_annotations_themed, render_line_with_inlay_hints,
    render_markdown_hover_popover, render_markdown_hover_popover_interactive, CodeLensPlacement,
    CodeLensViewZone, EditorCodeLens, EditorDocumentLink, EditorInlayHint, InlayLineLayout,
    InlayLineSegment, MarkdownBlock, MarkdownSpan, PeekKind, PeekLocationItem, PeekPreviewEdit,
    PeekViewWidget, RenameInputWidget, SignatureEntry, SignatureHelpWidget, SignatureParamInfo,
};
pub use minimap::{
    MinimapAutohide, MinimapGitChangeKind, MinimapMarkers, MinimapRenderMode,
    MinimapSectionHeader, MinimapSide, MinimapState,
};
pub use sticky_scroll::{
    compute_sticky_scroll_from_symbols, compute_sticky_scroll_lines, hit_test_sticky_scroll,
    render_sticky_scroll, render_sticky_scroll_aligned, render_sticky_scroll_with_hover,
    StickyScrollConfig, StickyScrollLine, StickyScrollModel, StickyScrollScopeSource,
    StickyScrollSymbol, StickyScrollSymbolKind,
};
pub use crate::viewmodel::WrappingIndent;

use crate::completion::{
    AutocompleteWidget, CompletionItem, CompletionItemKind, CompletionResolveHook,
};
use crate::cursor::{CursorState, Position, Range, RangeEdit, Selection};
use crate::document::{EndOfLine, TextDocument, TextEncoding};
use crate::find_replace::{
    FindReplaceAction, FindReplaceClickTarget, FindReplaceFocus, FindReplaceWidget,
};
use crate::folding::{FoldingModel, FoldingPersistenceState, LspFoldingRange};
use crate::language_config::LanguageConfiguration;
use crate::merge::{parse_merge_conflicts, ConflictLineRange, ConflictRegion};
use crate::model::piece_table::{
    byte_offset_to_utf16_col, display_col_to_utf16_col, utf16_col_to_byte_offset,
    utf16_col_to_display_col, PieceTable,
};
use crate::model::undo_redo::{TextEdit, TypingEditKind, UndoRedoStack};
use crate::snippets::{
    convert_expanded_snippet_to_crlf, expand_snippet_with_context, SnippetContext,
    SnippetRegistry, SnippetSession,
};
use crate::syntax::{GrammarRegistry, SemanticTokenSpan, SyntaxHighlighter};
#[cfg(all(test, feature = "desktop"))]
use crate::syntax::SyntaxScope;
use crate::viewmodel::{
    DecorationKind, DecorationModel, DiagnosticSeverity, EditorDiagnostic, LineDecoration,
    OverviewRulerMarker, TextEditorDecorationType, VisualLayout, WrapSegment,
};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use parking_lot::{Mutex, RwLock};
use rustcode_platform::accessibility::{
    AccessibilitySupport, AccessibleLive, AccessibleNode, AccessibleRole, AccessibleState,
    AccessibleTextSelection,
};
use rustcode_platform::fs::{FileMetadata, FileSystemError, FileSystemService};
use rustcode_platform::render::{
    measure_label_width, measure_label_width_styled, push_label_glyph_runs, render_ime_preedit,
    CursorShape, Edges, EventResult, FontMetrics, GlyphRun, ImeComposition, InputEvent, KeyCode,
    MarkdownSurfaceState, MouseButton, Point, Quad, Rect, Rgba, Scene, Shadow, VectorPath, View,
    WorkbenchThemeStyles,
};
#[cfg(test)]
use rustcode_platform::render::StrokeStyle;
use rustcode_platform::theme::ColorTheme;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

pub type CompletionProviderFn =
    Arc<dyn Fn(&str, Position, Option<char>) -> Vec<CompletionItem> + Send + Sync>;

pub type ClipboardReadFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type ClipboardWriteFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspHoverInfo {
    pub contents: String,
    pub range: Option<Range>,
    pub position: Position,
}

/// Guess a document's indentation like VS Code's `editor.detectIndentation`: returns
/// `(insert_spaces, tab_size)` from the first lines of `buf`, or `None` when the text
/// doesn't show one (hand-test note E3).
pub fn guess_indentation(buf: &crate::model::PieceTable) -> Option<(bool, usize)> {
    const MAX_LINES: usize = 10_000;
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    let mut deltas = [0usize; 9];
    let mut prev_spaces: Option<usize> = None;
    let mut line = String::new();
    for idx in 0..buf.line_count().min(MAX_LINES) {
        if !buf.copy_line_content_into(idx, &mut line) || line.trim().is_empty() {
            continue;
        }
        if line.len() > 10_000 {
            continue;
        }
        let first = line.as_bytes()[0];
        let spaces = line.bytes().take_while(|&b| b == b' ').count();
        if first == b'\t' {
            tab_lines += 1;
            prev_spaces = None;
            continue;
        }
        if spaces > 0 {
            space_lines += 1;
        }
        if let Some(prev) = prev_spaces {
            let d = spaces.abs_diff(prev);
            if (2..=8).contains(&d) {
                deltas[d] += 1;
            }
        }
        prev_spaces = Some(spaces);
    }
    if tab_lines > space_lines {
        return Some((false, 0));
    }
    if space_lines == 0 {
        return None;
    }
    // Most frequent step between neighbouring lines; on a tie prefer the smaller one, since a
    // two-space file also has four-space jumps.
    let (best, count) = (2..=8).map(|d| (d, deltas[d])).fold((0, 0), |acc, cur| {
        if cur.1 > acc.1 {
            cur
        } else {
            acc
        }
    });
    (count > 0).then_some((true, best))
}

/// Name of the opening tag that `line_before_cursor` just finished (`...<p class="x">`), if it
/// should get a closing tag.
pub fn html_tag_to_auto_close(line_before_cursor: &str) -> Option<String> {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr", "keygen", "command",
    ];
    let body = line_before_cursor.strip_suffix('>')?;
    if body.ends_with('/') {
        return None;
    }
    let open = body.rfind('<')?;
    let inner = &body[open + 1..];
    if inner.contains('>') {
        return None;
    }
    let name_len = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.' | '_')))
        .unwrap_or(inner.len());
    let name = &inner[..name_len];
    let rest = &inner[name_len..];
    if !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || !(rest.is_empty() || rest.starts_with(char::is_whitespace))
        || rest.matches('"').count() % 2 == 1
        || rest.matches('\'').count() % 2 == 1
        || VOID.contains(&name.to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(name.to_string())
}

/// Like VS Code's `editor.stopRenderingLineAfter` (10000 characters): text past this many bytes
/// of one line is not drawn.
pub const STOP_RENDERING_LINE_AFTER_BYTES: usize = 10_000;
/// Width of `line`, shaping at most `STOP_RENDERING_LINE_AFTER_BYTES` of it and counting the rest
/// as one character width per UTF-16 unit, the same way the renderer places them.
pub fn bounded_line_width(font: &FontMetrics, line: &str, tab_size: usize) -> f32 {
    if line.len() <= STOP_RENDERING_LINE_AFTER_BYTES {
        return font.line_full_width(line, tab_size);
    }
    let mut cut = STOP_RENDERING_LINE_AFTER_BYTES;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    let rest_cols = line[cut..].encode_utf16().count();
    font.line_full_width(&line[..cut], tab_size) + rest_cols as f32 * font.char_width
}

/// X offset of UTF-16 column `col` in `line`, matching how the renderer places text past
/// `STOP_RENDERING_LINE_AFTER_BYTES` (see [`bounded_line_width`]).
pub fn bounded_utf16_col_x(font: &FontMetrics, line: &str, col: usize, tab_size: usize) -> f32 {
    if line.len() <= STOP_RENDERING_LINE_AFTER_BYTES {
        return font.line_utf16_col_x(line, col, tab_size);
    }
    let mut cut = STOP_RENDERING_LINE_AFTER_BYTES;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    let shown = &line[..cut];
    let shown_cols = shown.encode_utf16().count();
    if col <= shown_cols {
        font.line_utf16_col_x(shown, col, tab_size)
    } else {
        font.line_full_width(shown, tab_size) + (col - shown_cols) as f32 * font.char_width
    }
}

/// Furthest the view scrolls sideways, in character widths: far enough for a line of a few
/// megabytes, near enough that `f32` pixel positions stay exact to a pixel.
const MAX_SCROLL_LEFT_COLS: f32 = 2_000_000.0;

/// Default VS Code `editor.maxTokenizationLineLength` (lines longer than this skip syntax tokenization).
pub const DEFAULT_MAX_TOKENIZATION_LINE_LENGTH: usize = 20_000;
/// VS Code / Monaco large-file optimization byte threshold (20 MiB).
pub const LARGE_FILE_OPTIMIZATION_BYTE_THRESHOLD: usize = 20 * 1024 * 1024;
/// VS Code / Monaco large-file optimization line-count threshold (300,000 lines).
pub const LARGE_FILE_OPTIMIZATION_LINE_THRESHOLD: usize = 300_000;
/// Default VS Code `editor.wordSeparators`.
pub const DEFAULT_WORD_SEPARATORS: &str = "`~!@#$%^&*()-=+[{]}\\|;:'\",.<>/?";

#[derive(Debug, Clone, PartialEq)]
pub enum EditorAction {
    GoToDefinition(Position),
    FormatDocument,
    OpenCommandPalette,
    HoverRequested(Position),
    TriggerSignatureHelp(Position),
    PeekReferences(Position),
    GoToImplementation(Position),
    GoToTypeDefinition(Position),
    StartRename(Position),
    RenameConfirm {
        position: Position,
        new_name: String,
        preview: bool,
    },
    PeekNavigate {
        uri: String,
        range: Range,
    },
    ExecuteCodeLens {
        command: String,
        arguments: Vec<serde_json::Value>,
    },
    OpenDocumentLink {
        target: String,
    },
    ShowCallHierarchy(Position),
    ShowTypeHierarchy(Position),
    ExecuteCommand(String),
}

/// VS Code `editor.renderWhitespace` modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum RenderWhitespace {
    None,
    Boundary,
    #[default]
    Selection,
    Trailing,
    All,
}

impl RenderWhitespace {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "boundary" => Self::Boundary,
            "trailing" => Self::Trailing,
            "all" => Self::All,
            _ => Self::Selection,
        }
    }
}

/// VS Code `editor.lineNumbers` display modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LineNumbersMode {
    #[default]
    On,
    Relative,
    Interval,
    Off,
}

impl LineNumbersMode {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "relative" => Self::Relative,
            "interval" => Self::Interval,
            "off" => Self::Off,
            _ => Self::On,
        }
    }
}

/// VS Code `editor.cursorStyle` rendering modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum CursorStyle {
    #[default]
    Line,
    Block,
    Underline,
    LineThin,
    BlockOutline,
    UnderlineThin,
}

impl CursorStyle {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "block" => Self::Block,
            "underline" => Self::Underline,
            "line-thin" | "linethin" => Self::LineThin,
            "block-outline" | "blockoutline" => Self::BlockOutline,
            "underline-thin" | "underlinethin" => Self::UnderlineThin,
            _ => Self::Line,
        }
    }
}

/// Gutter Git diff marker kind for a buffer line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GitGutterChangeKind {
    Added,
    Modified,
    Deleted,
}

/// Lightbulb Quick Fix indicator attached to a 0-based buffer line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCodeActionIndicator {
    pub line: usize,
    pub title: String,
    pub is_preferred: bool,
}

/// Case transformation targets for `TransformCase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformCaseKind {
    Upper,
    Lower,
    Title,
    Snake,
    Camel,
    Kebab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingChord {
    CtrlK,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarAxis {
    Vertical,
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ScrollbarDrag {
    axis: ScrollbarAxis,
    grab_offset: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DragSelectionMode {
    None,
    Char,
    Word(Position, Position),
    Line(usize),
    /// Shift+Alt+drag rectangular selection from this corner.
    Column(Position),
    /// Drag-and-drop selected text to a new drop target position.
    DragText {
        source: Selection,
        drop_target: Position,
        moved: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum WordWrapMode {
    #[default]
    Off,
    On,
    WordWrapColumn,
    Bounded,
}

impl WordWrapMode {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim() {
            "on" => Self::On,
            "wordWrapColumn" | "wordwrapcolumn" => Self::WordWrapColumn,
            "bounded" => Self::Bounded,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorGutterAction {
    BreakpointToggled { line: usize, added: bool },
    /// Emitted when a gutter fold chevron is clicked. `line` is the 0-based buffer line index.
    FoldToggled { line: usize, collapsed: bool },
}

#[derive(Debug, Clone)]
struct CachedVisualLayout {
    buffer_epoch: u64,
    folding_epoch: u64,
    collapsed_fingerprint: u64,
    max_cols: Option<usize>,
    wrapping_indent: WrappingIndent,
    tab_size: usize,
    large_bytes: usize,
    large_lines: usize,
    buf_len: usize,
    line_count: usize,
    has_collapsed: bool,
    layout: VisualLayout,
}

#[derive(Debug, Clone)]
struct CachedMaxLineWidth {
    buf_revision: u64,
    buffer_epoch: u64,
    buf_len: usize,
    line_count: usize,
    tab_size: usize,
    font_family: String,
    font_size_bits: u32,
    char_width_bits: u32,
    font_weight: u16,
    letter_spacing_bits: u32,
    font_ligatures: rustcode_platform::render::FontLigatures,
    is_fixed_grid: bool,
    large_window_bucket: Option<usize>,
    max_width: f32,
}

#[derive(Debug, Clone)]
struct CursorUndoSnapshot {
    pre_sels: Vec<Selection>,
    post_sels: Vec<Selection>,
    fold_shifts: Vec<(usize, isize)>,
    pre_eol: Option<EndOfLine>,
    post_eol: Option<EndOfLine>,
}

/// How long scrollbar sliders take to fade out after the pointer leaves the editor.
pub use rustcode_platform::render::SCROLLBAR_FADE;

pub struct EditorView {
    pub buffer: Arc<RwLock<PieceTable>>,
    pub cursor_state: CursorState,
    pub undo_stack: UndoRedoStack,
    pub scroll_top: f32,
    pub scroll_left: f32,
    /// `editor.smoothScrolling`: wheel input sets a target the view eases towards.
    pub smooth_scrolling: bool,
    scroll_target: Option<f32>,
    pub is_focused: bool,
    pub cursor_blink_visible: bool,
    pub syntax_highlighter: Mutex<Option<SyntaxHighlighter>>,
    pub document: Option<Arc<RwLock<TextDocument>>>,
    pub autocomplete: AutocompleteWidget,
    pub completion_provider: Option<CompletionProviderFn>,
    pub diagnostics: Vec<EditorDiagnostic>,
    pub hovered_diagnostic: Option<EditorDiagnostic>,
    pub hovered_selection_anchor: bool,
    pub hover_position: Option<Point>,
    pub lsp_hover: Option<LspHoverInfo>,
    pub hover_request_position: Option<Position>,
    pub hover_surface: Mutex<MarkdownSurfaceState>,
    pub last_action: Option<EditorAction>,
    pub breakpoints: BTreeSet<usize>,
    pub execution_line: Option<usize>,
    pub last_gutter_action: Option<EditorGutterAction>,
    pub minimap_enabled: bool,
    pub minimap_width: f32,
    pub minimap_dragging: bool,
    pub minimap_state: MinimapState,
    pub folding_model: FoldingModel,
    pub word_wrap: WordWrapMode,
    pub word_wrap_column: usize,
    pub wrapping_indent: WrappingIndent,
    pub find_replace: FindReplaceWidget,
    pub tab_size: usize,
    pub insert_spaces: bool,
    /// `editor.detectIndentation` result for this document, guessed once: `Some(None)` means
    /// the text gave no clear answer (use the settings).
    pub detected_indentation: Option<Option<(bool, usize)>>,
    /// The indentation was picked by hand (status bar, Convert Indentation): settings
    /// syncs leave it alone.
    pub indentation_chosen_by_hand: bool,
    pub auto_closing_brackets: bool,
    pub context_menu: EditorContextMenu,
    pub custom_comment_config: Option<CommentConfig>,
    pub signature_help: SignatureHelpWidget,
    pub peek_view: PeekViewWidget,
    pub rename_input: RenameInputWidget,
    /// Short message shown at the cursor, like VS Code's `MessageController` ("No definition
    /// found for 'x'"). Holds the text and the cursor position it belongs to.
    pub inline_message: Option<(String, Position)>,
    pub inlay_hints: Vec<EditorInlayHint>,
    pub code_lenses: Vec<EditorCodeLens>,
    pub document_links: Vec<EditorDocumentLink>,
    pub quick_suggestions_enabled: bool,
    pub snippet_session: Option<SnippetSession>,
    pub snippet_registry: SnippetRegistry,
    pub language_config: Option<LanguageConfiguration>,
    pub sticky_scroll_enabled: bool,
    pub sticky_scroll_max_lines: usize,
    /// `editor.multiCursorModifier` is `ctrlCmd`: Ctrl+Click adds a cursor and Alt+Click goes
    /// to the definition, the other way round from the default `alt`.
    pub multi_cursor_modifier_ctrl: bool,
    /// `editor.columnSelection`: mouse drags and Shift+Arrows make column (box) selections.
    pub column_selection: bool,
    pub sticky_scroll_model: StickyScrollModel,
    pub bracket_color_config: BracketColorConfig,
    pub inline_blame_enabled: bool,
    pub blame_annotations: HashMap<usize, String>,
    pub merge_conflicts: Vec<ConflictRegion>,
    merge_code_lenses: Vec<EditorCodeLens>,
    pub ime_composition: Option<ImeComposition>,
    pub ime_enabled: bool,
    pub accessibility_support: AccessibilitySupport,
    pub max_tokenization_line_length: usize,
    pub large_file_byte_threshold: usize,
    pub large_file_line_threshold: usize,
    pub is_read_only: bool,
    pub word_separators: String,
    pub overtype_mode: bool,
    /// `editor.action.toggleTabFocusMode` (`Ctrl+M`): Tab moves focus out of the editor
    /// instead of inserting indentation.
    pub tab_focus_mode: bool,
    pub auto_indent_on_paste: bool,
    pub format_on_type_enabled: bool,
    pub format_on_type_trigger_chars: Vec<char>,
    pub trim_trailing_whitespace_on_save: bool,
    pub insert_final_newline_on_save: bool,
    pub trim_final_newlines_on_save: bool,
    pub linked_editing_enabled: bool,
    pub linked_editing_ranges: Vec<Range>,
    pub render_whitespace: RenderWhitespace,
    pub render_control_characters: bool,
    pub rulers: Vec<usize>,
    pub line_numbers: LineNumbersMode,
    pub cursor_style: CursorStyle,
    pub render_indent_guides: bool,
    pub highlight_active_indent_guide: bool,
    pub occurrences_highlight: bool,
    /// Whole lines (first, last; 0-based) drawn with `editor.rangeHighlightBackground`, like
    /// the line Go to Line previews before it is picked.
    pub range_highlight: Option<(usize, usize)>,
    pub lightbulb_enabled: bool,
    pub git_diff_lines: BTreeMap<usize, GitGutterChangeKind>,
    pub quick_fix_actions: Vec<EditorCodeActionIndicator>,
    pub decoration_model: DecorationModel,
    a11y_line_state: Arc<Mutex<Option<(usize, String)>>>,
    language_id: Option<String>,
    clipboard_buffer: Arc<Mutex<String>>,
    clipboard_read: Option<ClipboardReadFn>,
    clipboard_write: Option<ClipboardWriteFn>,
    last_copied_line: Option<String>,
    is_selecting: bool,
    drag_mode: DragSelectionMode,
    scrollbar_dragging: Option<ScrollbarDrag>,
    /// Pointer is over this editor: its scrollbar sliders show (`scrollbar.vertical: auto`).
    /// Shared slider visibility: shown while hovered or just scrolled, then faded out.
    scrollbar_fade: rustcode_platform::render::ScrollbarFade,
    /// `editor.showFoldingControls`
    pub folding_controls: FoldingControls,
    /// The pointer is over the gutter, which shows the fold arrows.
    gutter_hovered: bool,
    /// Gutter width of the last frame, for hover hit-testing.
    last_gutter_w: Mutex<f32>,
    last_click_time: Option<Instant>,
    last_click_pos: Option<Point>,
    consecutive_clicks: u32,
    preferred_visual_col: Option<usize>,
    auto_closed_offsets: BTreeSet<usize>,
    cursor_undo_snapshots: Vec<Option<CursorUndoSnapshot>>,
    cursor_redo_snapshots: Vec<Option<CursorUndoSnapshot>>,
    /// Earlier selections for `cursorUndo`.
    selection_history: Vec<Vec<Selection>>,
    /// Redo selections for `cursorRedo`.
    selection_redo_history: Vec<Vec<Selection>>,
    /// `(before, after)` of each smart-select expansion, for shrinking.
    expand_history: Vec<(Vec<Selection>, Vec<Selection>)>,
    last_render_bounds: Mutex<Option<(Rect, FontMetrics)>>,
    comment_threads: Vec<EditorCommentThread>,
    eol: EndOfLine,
    pending_chord: Option<PendingChord>,
    pending_format_selection: Option<Range>,
    pending_format_on_type: Option<(Position, char)>,
    pending_quick_fix: Option<Position>,
    column_select_anchor: Option<(usize, usize)>,
    column_select_focus: Option<(usize, usize)>,
    /// UTF-8 byte offset of the selection anchor (`editor.action.setSelectionAnchor`).
    selection_anchor_offset: Option<usize>,
    pub workspace_folder: Option<std::path::PathBuf>,
    pub workspace_name: Option<String>,
    visual_layout_cache: Mutex<Option<CachedVisualLayout>>,
    max_line_width_cache: Mutex<Option<CachedMaxLineWidth>>,
    visual_layout_rebuilds: AtomicUsize,
    buffer_layout_epoch: AtomicU64,
    folding_layout_epoch: AtomicU64,
    last_effective_wrap_cols: Mutex<Option<usize>>,
    minimap_section_headers: Mutex<(u64, Vec<MinimapSectionHeader>)>,
    snippet_choice_bounds: Mutex<Option<Rect>>,
    snippet_choice_window_start: Mutex<usize>,
    in_snippet_mirror_sync: bool,
    #[cfg(feature = "desktop")]
    ts_text_cache: Mutex<Option<String>>,
}

impl EditorView {
    pub fn new(buffer: Arc<RwLock<PieceTable>>) -> Self {
        Self::new_inner(buffer, true)
    }

    /// Construct an `EditorView` without eagerly computing plaintext indentation folding ranges,
    /// intended for callers that immediately call [`Self::set_language`].
    pub fn new_without_folding(buffer: Arc<RwLock<PieceTable>>) -> Self {
        Self::new_inner(buffer, false)
    }

    fn new_inner(buffer: Arc<RwLock<PieceTable>>, compute_folding: bool) -> Self {
        let mut folding_model = FoldingModel::new();
        if compute_folding {
            let buf = buffer.read();
            if buf.len() < LARGE_FILE_OPTIMIZATION_BYTE_THRESHOLD
                && buf.line_count() < LARGE_FILE_OPTIMIZATION_LINE_THRESHOLD
            {
                folding_model.compute_from_buffer(&buf, None);
            }
        }
        let mut view = Self {
            buffer,
            cursor_state: CursorState::new(),
            undo_stack: UndoRedoStack::new(),
            scroll_top: 0.0,
            scroll_left: 0.0,
            is_focused: true,
            cursor_blink_visible: true,
            syntax_highlighter: Mutex::new(None),
            document: None,
            autocomplete: AutocompleteWidget::new(),
            completion_provider: None,
            diagnostics: Vec::new(),
            hovered_diagnostic: None,
            hovered_selection_anchor: false,
            hover_position: None,
            lsp_hover: None,
            hover_request_position: None,
            hover_surface: Mutex::new(MarkdownSurfaceState::default()),
            last_action: None,
            breakpoints: BTreeSet::new(),
            execution_line: None,
            last_gutter_action: None,
            minimap_enabled: true,
            minimap_width: minimap::DEFAULT_MINIMAP_WIDTH,
            minimap_dragging: false,
            minimap_state: MinimapState::default(),
            folding_model,
            word_wrap: WordWrapMode::Off,
            word_wrap_column: 80,
            wrapping_indent: WrappingIndent::Same,
            find_replace: FindReplaceWidget::new(),
            tab_size: 4,
            insert_spaces: true,
            detected_indentation: None,
            indentation_chosen_by_hand: false,
            auto_closing_brackets: true,
            context_menu: EditorContextMenu::new(),
            custom_comment_config: None,
            signature_help: SignatureHelpWidget::new(),
            peek_view: PeekViewWidget::new(),
            rename_input: RenameInputWidget::new(),
            inline_message: None,
            inlay_hints: Vec::new(),
            code_lenses: Vec::new(),
            document_links: Vec::new(),
            quick_suggestions_enabled: false,
            snippet_session: None,
            snippet_registry: SnippetRegistry::with_builtins(),
            language_config: None,
            sticky_scroll_enabled: true,
            sticky_scroll_max_lines: 5,
            multi_cursor_modifier_ctrl: false,
            column_selection: false,
            sticky_scroll_model: StickyScrollModel::new(),
            bracket_color_config: BracketColorConfig::default(),
            inline_blame_enabled: false,
            blame_annotations: HashMap::new(),
            merge_conflicts: Vec::new(),
            merge_code_lenses: Vec::new(),
            ime_composition: None,
            ime_enabled: false,
            accessibility_support: AccessibilitySupport::Auto,
            max_tokenization_line_length: DEFAULT_MAX_TOKENIZATION_LINE_LENGTH,
            large_file_byte_threshold: LARGE_FILE_OPTIMIZATION_BYTE_THRESHOLD,
            large_file_line_threshold: LARGE_FILE_OPTIMIZATION_LINE_THRESHOLD,
            is_read_only: false,
            word_separators: DEFAULT_WORD_SEPARATORS.to_string(),
            overtype_mode: false,
            tab_focus_mode: false,
            auto_indent_on_paste: true,
            format_on_type_enabled: false,
            format_on_type_trigger_chars: vec![';', '}', '\n'],
            trim_trailing_whitespace_on_save: false,
            insert_final_newline_on_save: false,
            trim_final_newlines_on_save: false,
            linked_editing_enabled: true,
            linked_editing_ranges: Vec::new(),
            render_whitespace: RenderWhitespace::Selection,
            render_control_characters: true,
            rulers: Vec::new(),
            line_numbers: LineNumbersMode::On,
            cursor_style: CursorStyle::Line,
            render_indent_guides: true,
            highlight_active_indent_guide: true,
            occurrences_highlight: true,
            range_highlight: None,
            lightbulb_enabled: true,
            git_diff_lines: BTreeMap::new(),
            quick_fix_actions: Vec::new(),
            decoration_model: DecorationModel::new(),
            a11y_line_state: Arc::new(Mutex::new(None)),
            language_id: None,
            clipboard_buffer: Arc::new(Mutex::new(String::new())),
            clipboard_read: None,
            clipboard_write: None,
            last_copied_line: None,
            is_selecting: false,
            drag_mode: DragSelectionMode::None,
            scrollbar_dragging: None,
            scrollbar_fade: rustcode_platform::render::ScrollbarFade::new(),
            folding_controls: FoldingControls::default(),
            gutter_hovered: false,
            last_gutter_w: Mutex::new(0.0),
            last_click_time: None,
            last_click_pos: None,
            consecutive_clicks: 0,
            smooth_scrolling: false,
            scroll_target: None,
            preferred_visual_col: None,
            auto_closed_offsets: BTreeSet::new(),
            selection_history: Vec::new(),
            selection_redo_history: Vec::new(),
            expand_history: Vec::new(),
            cursor_undo_snapshots: Vec::new(),
            cursor_redo_snapshots: Vec::new(),
            last_render_bounds: Mutex::new(None),
            comment_threads: Vec::new(),
            eol: EndOfLine::Lf,
            pending_chord: None,
            pending_format_selection: None,
            pending_format_on_type: None,
            pending_quick_fix: None,
            column_select_anchor: None,
            column_select_focus: None,
            selection_anchor_offset: None,
            workspace_folder: None,
            workspace_name: None,
            visual_layout_cache: Mutex::new(None),
            max_line_width_cache: Mutex::new(None),
            visual_layout_rebuilds: AtomicUsize::new(0),
            buffer_layout_epoch: AtomicU64::new(0),
            folding_layout_epoch: AtomicU64::new(0),
            last_effective_wrap_cols: Mutex::new(None),
            minimap_section_headers: Mutex::new((u64::MAX, Vec::new())),
            snippet_choice_bounds: Mutex::new(None),
            snippet_choice_window_start: Mutex::new(0),
            in_snippet_mirror_sync: false,
            #[cfg(feature = "desktop")]
            ts_text_cache: Mutex::new(None),
        };
        view.refresh_merge_conflicts();
        view
    }

    /// Construct a read-only binary/hex viewer `EditorView` from raw file bytes.
    pub fn from_binary_bytes(bytes: Vec<u8>, path: Option<std::path::PathBuf>) -> Self {
        let doc = Arc::new(RwLock::new(TextDocument::from_binary_bytes(bytes, path)));
        Self::from_document(doc)
    }

    /// Returns `true` when displaying a read-only binary/hex viewer fallback document.
    pub fn is_binary_viewer(&self) -> bool {
        self.document.as_ref().is_some_and(|d| d.read().is_binary)
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.is_read_only = read_only;
    }

    pub fn set_max_tokenization_line_length(&mut self, limit: usize) {
        self.max_tokenization_line_length = limit;
    }

    pub fn with_max_tokenization_line_length(mut self, limit: usize) -> Self {
        self.max_tokenization_line_length = limit;
        self
    }

    pub fn set_word_separators(&mut self, separators: impl Into<String>) {
        self.word_separators = separators.into();
    }

    pub fn word_separators(&self) -> &str {
        &self.word_separators
    }

    pub fn set_overtype_mode(&mut self, enabled: bool) {
        self.overtype_mode = enabled;
    }

    pub fn toggle_overtype_mode(&mut self) -> bool {
        self.overtype_mode = !self.overtype_mode;
        self.overtype_mode
    }

    pub fn set_tab_focus_mode(&mut self, enabled: bool) {
        self.tab_focus_mode = enabled;
    }

    pub fn toggle_tab_focus_mode(&mut self) -> bool {
        self.tab_focus_mode = !self.tab_focus_mode;
        self.tab_focus_mode
    }

    pub fn set_render_whitespace(&mut self, mode: RenderWhitespace) {
        self.render_whitespace = mode;
    }

    pub fn set_render_control_characters(&mut self, enabled: bool) {
        self.render_control_characters = enabled;
    }

    pub fn set_rulers(&mut self, rulers: Vec<usize>) {
        self.rulers = rulers;
    }

    pub fn set_line_numbers(&mut self, mode: LineNumbersMode) {
        self.line_numbers = mode;
    }

    pub fn set_cursor_style(&mut self, style: CursorStyle) {
        self.cursor_style = style;
    }

    pub fn set_render_indent_guides(&mut self, enabled: bool) {
        self.render_indent_guides = enabled;
    }

    pub fn set_occurrences_highlight(&mut self, enabled: bool) {
        self.occurrences_highlight = enabled;
    }

    pub fn set_git_diff_lines(&mut self, lines: BTreeMap<usize, GitGutterChangeKind>) {
        self.git_diff_lines = lines;
    }

    pub fn clear_git_diff_lines(&mut self) {
        self.git_diff_lines.clear();
    }

    pub fn set_quick_fix_actions(&mut self, actions: Vec<EditorCodeActionIndicator>) {
        self.quick_fix_actions = actions;
    }

    pub fn clear_quick_fix_actions(&mut self) {
        self.quick_fix_actions.clear();
    }

    pub fn take_format_selection_request(&mut self) -> Option<Range> {
        self.pending_format_selection.take()
    }

    pub fn take_format_on_type_request(&mut self) -> Option<(Position, char)> {
        self.pending_format_on_type.take()
    }

    pub fn take_quick_fix_request(&mut self) -> Option<Position> {
        self.pending_quick_fix.take()
    }

    pub fn trigger_quick_fix(&mut self, pos: Position) {
        self.pending_quick_fix = Some(pos);
        self.last_action = Some(EditorAction::ExecuteCommand(
            "editor.action.quickFix".to_string(),
        ));
    }

    pub fn has_quick_fix_on_line(&self, line: usize) -> bool {
        self.quick_fix_actions.iter().any(|a| a.line == line)
            || self
                .decoration_model
                .for_line(line)
                .into_iter()
                .any(|d| d.kind == DecorationKind::QuickFix)
            || (self.lightbulb_enabled
                && self.primary_position().line == line
                && !self.diagnostics_for_line(line).is_empty())
    }

    pub fn set_linked_editing_ranges(&mut self, ranges: Vec<Range>) {
        self.linked_editing_ranges = ranges;
    }

    pub fn clear_linked_editing_ranges(&mut self) {
        self.linked_editing_ranges.clear();
    }

    pub fn add_line_decoration(&mut self, decoration: LineDecoration) {
        self.decoration_model.add(decoration);
    }

    pub fn register_text_editor_decoration_type(&mut self, dec_type: TextEditorDecorationType) {
        self.decoration_model.register_type(dec_type);
    }

    pub fn toggle_breakpoint(&mut self, line: usize) -> bool {
        if self.breakpoints.contains(&line) {
            self.breakpoints.remove(&line);
            false
        } else {
            self.breakpoints.insert(line);
            true
        }
    }

    pub fn add_breakpoint(&mut self, line: usize) {
        self.breakpoints.insert(line);
    }

    pub fn remove_breakpoint(&mut self, line: usize) {
        self.breakpoints.remove(&line);
    }

    pub fn has_breakpoint(&self, line: usize) -> bool {
        self.breakpoints.contains(&line)
    }

    pub fn set_execution_line(&mut self, line: Option<usize>) {
        self.execution_line = line;
    }

    pub fn set_diagnostics(&mut self, diagnostics: Vec<EditorDiagnostic>) {
        self.diagnostics = diagnostics;
        self.hovered_diagnostic = None;
        self.hover_position = None;
    }

    pub fn clear_diagnostics(&mut self) {
        self.diagnostics.clear();
        self.hovered_diagnostic = None;
        self.hover_position = None;
    }

    pub fn diagnostics_for_line(&self, line: usize) -> Vec<&EditorDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.range.start.line <= line && d.range.end.line >= line)
            .collect()
    }

    pub fn diagnostic_at_position(&self, pos: Position) -> Option<&EditorDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| {
                if pos.line < d.range.start.line || pos.line > d.range.end.line {
                    return false;
                }
                if d.range.start.line == d.range.end.line {
                    pos.column >= d.range.start.column && pos.column <= d.range.end.column
                } else if pos.line == d.range.start.line {
                    pos.column >= d.range.start.column
                } else if pos.line == d.range.end.line {
                    pos.column <= d.range.end.column
                } else {
                    true
                }
            })
            .min_by_key(|d| d.severity as u8)
    }

    pub fn hover_card_bounds(
        diag: &EditorDiagnostic,
        mouse_pt: Point,
        bounds: Rect,
        font: &FontMetrics,
    ) -> Rect {
        let header_text = diag.formatted_header();
        let message_text = &diag.message;

        let header_w =
            measure_label_width_styled(&header_text, font, font.font_size * 0.9, true, false);
        let message_w = measure_label_width(message_text, font, font.font_size);
        let card_w = (header_w.max(message_w) + 28.0).max(180.0).min(bounds.width() - 40.0);
        let card_h = font.line_height * 2.0 + 16.0;

        let mut card_x = mouse_pt.x + 8.0;
        if card_x + card_w > bounds.max_x() - 10.0 {
            card_x = (bounds.max_x() - card_w - 10.0).max(bounds.min_x() + 10.0);
        }
        let mut card_y = mouse_pt.y + 16.0;
        if card_y + card_h > bounds.max_y() - 10.0 {
            card_y = (mouse_pt.y - card_h - 6.0).max(bounds.min_y() + 10.0);
        }

        Rect::from_xywh(card_x, card_y, card_w, card_h)
    }

    /// Screen-space bounding rectangle of the `"Selection Anchor"` hover tooltip card.
    pub fn selection_anchor_hover_bounds(
        mouse_pt: Point,
        bounds: Rect,
        font: &FontMetrics,
    ) -> Rect {
        let text = "Selection Anchor";
        let text_w = measure_label_width(text, font, font.font_size);
        let card_w = (text_w + 16.0).min((bounds.width() - 20.0).max(80.0));
        let card_h = font.line_height + 10.0;

        let mut card_x = mouse_pt.x + 8.0;
        if card_x + card_w > bounds.max_x() - 10.0 {
            card_x = (bounds.max_x() - card_w - 10.0).max(bounds.min_x() + 10.0);
        }
        let mut card_y = mouse_pt.y - card_h - 6.0;
        if card_y < bounds.min_y() + 4.0 {
            card_y = (mouse_pt.y + 16.0)
                .min((bounds.max_y() - card_h - 4.0).max(bounds.min_y() + 4.0));
        }

        Rect::from_xywh(card_x, card_y, card_w, card_h)
    }

    /// Screen-space bounding rectangle of the `selection-anchor` decoration cell within
    /// `bounds`, or `None` when no anchor is set or it is scrolled/folded out of view.
    pub fn selection_anchor_screen_rect(
        &self,
        bounds: Rect,
        gutter_w: f32,
        font: &FontMetrics,
    ) -> Option<Rect> {
        let anchor_off = self.selection_anchor_offset?;
        if !bounds.is_finite_positive() || !font.is_finite() || font.line_height <= 0.0 {
            return None;
        }
        let buf = self.buffer.read();
        let safe = buf.align_crlf_start(buf.floor_char_boundary(anchor_off.min(buf.len())));
        let (line, col) = buf.offset_to_position(safe);
        let anchor = Position::new(line, col);
        if self.folding_model.is_line_hidden(anchor.line) {
            return None;
        }
        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, font);
        let (total_rows, vis_row, rel_x, cell_w) =
            self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                let total_rows = visual.total_rows().max(1);
                let (vis_row, _vis_col) =
                    visual.buffer_pos_to_visual(anchor, &buf, &self.folding_model);
                let (rel_x, cell_w) = if let Some(seg) = visual.segment_at(vis_row, &buf) {
                    let line_content = buf.get_line_content(seg.buffer_line).unwrap_or_default();
                    let seg_slice = line_content
                        .get(seg.byte_start..seg.byte_end)
                        .unwrap_or_default();
                    let rel_col = if anchor.line == seg.buffer_line {
                        anchor.column.saturating_sub(seg.utf16_start)
                    } else {
                        seg.utf16_end.saturating_sub(seg.utf16_start)
                    };
                    let indent_x = seg.wrapped_indent_cols as f32 * font.char_width;
                    let start_x = font.line_utf16_col_x(seg_slice, rel_col, self.tab_size);
                    let end_x =
                        font.line_utf16_col_x(seg_slice, rel_col.saturating_add(1), self.tab_size);
                    let cw = if end_x > start_x {
                        (end_x - start_x).max(font.char_width.max(4.0))
                    } else {
                        font.char_width.max(4.0)
                    };
                    (indent_x + start_x, cw)
                } else {
                    (0.0, font.char_width.max(4.0))
                };
                (total_rows, vis_row, rel_x, cell_w)
            });
        let max_scroll_top = total_rows.saturating_sub(1) as f32;
        let scroll_top = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll_top)
        } else {
            0.0
        };
        let scroll_left = if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded)
            || !self.scroll_left.is_finite()
        {
            0.0
        } else {
            self.scroll_left.clamp(0.0, MAX_SCROLL_LEFT_COLS)
        };
        let (code_min_x, code_area_w) = self.code_horizontal_span(bounds, gutter_w);
        let text_area_x = code_min_x + 8.0;
        let x = text_area_x - scroll_left * font.char_width + rel_x;
        let y = bounds.min_y() + (vis_row as f32 - scroll_top) * font.line_height;
        if y + font.line_height <= bounds.min_y()
            || y >= bounds.max_y()
            || x + cell_w <= code_min_x
            || x >= code_min_x + code_area_w
        {
            return None;
        }
        Some(Rect::from_xywh(x, y, cell_w, font.line_height))
    }

    fn detected_language_id(&self) -> Option<String> {
        if let Some(lang_id) = &self.language_id {
            return Some(lang_id.clone());
        }
        if let Some(doc) = &self.document {
            return Some(doc.read().language_id.clone());
        }
        self.syntax_highlighter
            .lock()
            .as_ref()
            .map(|sh| sh.grammar().language_id().to_string())
    }

    pub fn recompute_folding(&mut self) {
        let lang = self.detected_language_id();
        let buf = self.buffer.read();
        self.folding_model.recompute(&buf, lang.as_deref());
        self.bump_folding_layout_epoch();
    }

    pub fn with_syntax(mut self, highlighter: SyntaxHighlighter) -> Self {
        let lang = highlighter.grammar().language_id().to_string();
        self.language_id = Some(lang.clone());
        *self.syntax_highlighter.lock() = Some(highlighter);
        {
            let buf = self.buffer.read();
            self.folding_model.compute_from_buffer(&buf, Some(&lang));
        }
        self
    }

    pub fn with_document(mut self, doc: Arc<RwLock<TextDocument>>) -> Self {
        self.set_document(doc);
        self
    }

    pub fn with_completion_provider(mut self, provider: CompletionProviderFn) -> Self {
        self.completion_provider = Some(provider);
        self
    }

    pub fn with_minimap(mut self, enabled: bool) -> Self {
        self.set_minimap_enabled(enabled);
        self
    }

    pub fn set_minimap_enabled(&mut self, enabled: bool) {
        self.minimap_enabled = enabled;
        self.minimap_state.enabled = enabled;
        if !enabled {
            self.minimap_dragging = false;
            self.minimap_state.dragging = false;
        }
    }

    pub fn set_minimap_render_mode(&mut self, mode: MinimapRenderMode) {
        self.minimap_state.render_mode = mode;
    }

    pub fn set_minimap_side(&mut self, side: MinimapSide) {
        if self.minimap_state.side != side {
            self.minimap_state.side = side;
            self.invalidate_visual_layout();
        }
    }

    /// Tell the editor whether the pointer is over it. Scrollbar sliders show while it is and
    /// fade out after it leaves; the minimap slider hides with it. Returns `true` on a change.
    pub fn set_pointer_inside(&mut self, inside: bool) -> bool {
        if !self.scrollbar_fade.set_hovered(inside, Instant::now()) {
            return false;
        }
        if !inside {
            self.minimap_state.hovered = false;
            self.gutter_hovered = false;
        }
        true
    }

    /// Whether the pointer is over this editor.
    pub fn is_pointer_inside(&self) -> bool {
        self.scrollbar_fade.is_hovered()
    }

    /// Opacity of the scrollbar sliders: 1 while hovered, dragged or just scrolled (also by
    /// keyboard), then fading to 0.
    pub fn scrollbar_slider_opacity(&self, now: Instant) -> f32 {
        if self.scrollbar_dragging.is_some() {
            return 1.0;
        }
        self.scrollbar_fade.opacity(now)
    }

    /// `true` while the sliders are fading out (the window keeps repainting until they are gone).
    pub fn is_scrollbar_fading(&self, now: Instant) -> bool {
        self.scrollbar_dragging.is_none() && self.scrollbar_fade.is_animating(now)
    }

    pub fn set_minimap_autohide(&mut self, autohide: MinimapAutohide) {
        self.minimap_state.autohide = autohide;
    }

    pub fn set_minimap_show_section_headers(&mut self, show: bool) {
        self.minimap_state.show_section_headers = show;
    }

    pub fn with_word_wrap(mut self, mode: WordWrapMode) -> Self {
        self.set_word_wrap(mode);
        self
    }

    pub fn set_word_wrap(&mut self, mode: WordWrapMode) {
        if self.word_wrap == mode {
            return;
        }
        self.word_wrap = mode;
        self.invalidate_visual_layout();
        self.clamp_scroll_top();
    }

    pub fn with_word_wrap_column(mut self, col: usize) -> Self {
        self.set_word_wrap_column(col);
        self
    }

    pub fn set_word_wrap_column(&mut self, col: usize) {
        let clamped = col.max(1);
        if self.word_wrap_column == clamped {
            return;
        }
        self.word_wrap_column = clamped;
        self.invalidate_visual_layout();
        self.clamp_scroll_top();
    }

    pub fn with_wrapping_indent(mut self, indent: WrappingIndent) -> Self {
        self.set_wrapping_indent(indent);
        self
    }

    pub fn set_wrapping_indent(&mut self, indent: WrappingIndent) {
        if self.wrapping_indent == indent {
            return;
        }
        self.wrapping_indent = indent;
        self.invalidate_visual_layout();
        self.clamp_scroll_top();
    }

    pub fn invalidate_visual_layout(&self) {
        self.buffer_layout_epoch.fetch_add(1, Ordering::Relaxed);
        *self.visual_layout_cache.lock() = None;
    }

    fn bump_buffer_layout_epoch(&self) {
        self.buffer_layout_epoch.fetch_add(1, Ordering::Relaxed);
    }

    fn bump_folding_layout_epoch(&self) {
        self.folding_layout_epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// Incrementally update cached [`VisualLayout`] for an edited line range without re-wrapping
    /// unaffected lines.
    fn update_visual_layout_for_line_range(
        &self,
        buf: &PieceTable,
        start_line: usize,
        old_end_excl: usize,
        new_end_excl: usize,
    ) {
        let next_epoch = self.buffer_layout_epoch.fetch_add(1, Ordering::Relaxed) + 1;
        let fold_epoch = self.folding_layout_epoch.load(Ordering::Relaxed);
        let collapsed_fp = self.folding_model.collapsed_fingerprint();
        let mut cache = self.visual_layout_cache.lock();
        if let Some(entry) = cache.as_mut() {
            if entry.folding_epoch == fold_epoch
                && entry.collapsed_fingerprint == collapsed_fp
                && entry.wrapping_indent == self.wrapping_indent
                && entry.tab_size == self.tab_size.max(1)
                && entry.large_bytes == self.large_file_byte_threshold
                && entry.large_lines == self.large_file_line_threshold
                && entry.has_collapsed == self.folding_model.has_collapsed()
            {
                entry.layout.update_line_range(
                    buf,
                    &self.folding_model,
                    start_line,
                    old_end_excl,
                    new_end_excl,
                );
                entry.buffer_epoch = next_epoch;
                entry.buf_len = buf.len();
                entry.line_count = buf.line_count();
                return;
            }
        }
        *cache = None;
    }

    /// Number of full [`VisualLayout`] rebuilds performed (useful for verifying zero per-frame re-wraps).
    pub fn visual_layout_rebuild_count(&self) -> usize {
        self.visual_layout_rebuilds.load(Ordering::Relaxed)
    }

    pub(crate) fn with_visual_layout<R>(
        &self,
        buf: &PieceTable,
        max_cols: Option<usize>,
        f: impl FnOnce(&VisualLayout) -> R,
    ) -> R {
        let buffer_epoch = self.buffer_layout_epoch.load(Ordering::Relaxed);
        let folding_epoch = self.folding_layout_epoch.load(Ordering::Relaxed);
        let collapsed_fp = self.folding_model.collapsed_fingerprint();
        let tab_sz = self.tab_size.max(1);
        let buf_len = buf.len();
        let line_count = buf.line_count();
        let has_collapsed = self.folding_model.has_collapsed();
        let mut cache = self.visual_layout_cache.lock();
        let is_hit = cache.as_ref().is_some_and(|c| {
            c.buffer_epoch == buffer_epoch
                && c.folding_epoch == folding_epoch
                && c.collapsed_fingerprint == collapsed_fp
                && c.max_cols == max_cols
                && c.wrapping_indent == self.wrapping_indent
                && c.tab_size == tab_sz
                && c.large_bytes == self.large_file_byte_threshold
                && c.large_lines == self.large_file_line_threshold
                && c.buf_len == buf_len
                && c.line_count == line_count
                && c.has_collapsed == has_collapsed
        });
        if !is_hit {
            let layout = VisualLayout::build_with_options(
                buf,
                &self.folding_model,
                max_cols,
                self.wrapping_indent,
                tab_sz,
                self.large_file_byte_threshold,
                self.large_file_line_threshold,
            );
            self.visual_layout_rebuilds.fetch_add(1, Ordering::Relaxed);
            *cache = Some(CachedVisualLayout {
                buffer_epoch,
                folding_epoch,
                collapsed_fingerprint: collapsed_fp,
                max_cols,
                wrapping_indent: self.wrapping_indent,
                tab_size: tab_sz,
                large_bytes: self.large_file_byte_threshold,
                large_lines: self.large_file_line_threshold,
                buf_len,
                line_count,
                has_collapsed,
                layout,
            });
        }
        f(&cache.as_ref().unwrap().layout)
    }

    fn current_wrap_columns(&self) -> Option<usize> {
        match self.word_wrap {
            WordWrapMode::Off => None,
            WordWrapMode::WordWrapColumn => Some(self.word_wrap_column.max(1)),
            WordWrapMode::On => {
                (*self.last_effective_wrap_cols.lock()).or(Some(self.word_wrap_column.max(1)))
            }
            WordWrapMode::Bounded => (*self.last_effective_wrap_cols.lock())
                .map(|c| c.min(self.word_wrap_column.max(1)).max(1))
                .or(Some(self.word_wrap_column.max(1))),
        }
    }

    fn clamp_scroll_top(&mut self) {
        if !self.scroll_top.is_finite() || self.scroll_top <= 0.0 {
            self.scroll_top = 0.0;
            return;
        }
        let cached = self.last_render_bounds.lock().clone();
        let max_scroll_top = {
            let buf = self.buffer.read();
            if let Some((bounds, font)) = cached {
                let gutter_w = self.gutter_width(&font);
                let max_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                self.with_visual_layout(&buf, max_cols, |v| {
                    v.total_rows().saturating_sub(1) as f32
                })
            } else {
                match self.word_wrap {
                    WordWrapMode::Off => self
                        .folding_model
                        .visible_line_count(buf.line_count())
                        .saturating_sub(1) as f32,
                    WordWrapMode::WordWrapColumn => self.with_visual_layout(
                        &buf,
                        Some(self.word_wrap_column.max(1)),
                        |v| v.total_rows().saturating_sub(1) as f32,
                    ),
                    WordWrapMode::On | WordWrapMode::Bounded => {
                        if buf.len() >= self.large_file_byte_threshold
                            || buf.line_count() >= self.large_file_line_threshold
                        {
                            buf.line_count().saturating_sub(1) as f32
                        } else {
                            let worst_case_rows: usize = (0..buf.line_count())
                                .filter(|&i| !self.folding_model.is_line_hidden(i))
                                .map(|i| {
                                    buf.get_line_content(i).map_or(1, |s| s.chars().count().max(1))
                                })
                                .sum();
                            worst_case_rows.saturating_sub(1) as f32
                        }
                    }
                }
            }
        };
        self.scroll_top = self.scroll_top.clamp(0.0, max_scroll_top);
    }

    fn record_cursor_undo_snapshot(
        &mut self,
        prev_past_len: usize,
        pre_sels: Vec<Selection>,
        post_sels: Vec<Selection>,
        fold_shifts: Vec<(usize, isize)>,
    ) {
        let new_past_len = self.undo_stack.past_len();
        if new_past_len > prev_past_len {
            self.cursor_redo_snapshots.clear();
            let target_base = new_past_len - 1;
            if self.cursor_undo_snapshots.len() > target_base {
                self.cursor_undo_snapshots.truncate(target_base);
            }
            while self.cursor_undo_snapshots.len() < target_base {
                self.cursor_undo_snapshots.push(None);
            }
            self.cursor_undo_snapshots.push(Some(CursorUndoSnapshot {
                pre_sels,
                post_sels,
                fold_shifts,
                pre_eol: None,
                post_eol: None,
            }));
        } else if new_past_len > 0 && new_past_len == prev_past_len {
            // Coalesced into the top undo element: keep original `pre_sels` and advance `post_sels`.
            self.cursor_redo_snapshots.clear();
            if self.cursor_undo_snapshots.len() == new_past_len {
                if let Some(Some(snap)) = self.cursor_undo_snapshots.last_mut() {
                    snap.post_sels = post_sels;
                    snap.fold_shifts.extend(fold_shifts);
                }
            }
        }
    }

    fn sync_document_dirty_state(&self) {
        if let Some(doc) = &self.document {
            doc.write()
                .mark_state_id(self.undo_stack.current_state_id());
        }
    }

    /// Horizontal `(code_min_x, code_max_x)` span of the code viewport accounting for gutter
    /// and minimap placement on either `MinimapSide::Right` or `MinimapSide::Left`.
    pub(crate) fn code_horizontal_span(&self, bounds: Rect, gutter_w: f32) -> (f32, f32) {
        let base_left = bounds.min_x() + gutter_w;
        let base_right = bounds.max_x();
        let Some(mm_rect) = self.minimap_rect_with_gutter(bounds, gutter_w) else {
            return (base_left, base_right);
        };
        match self.minimap_state.side {
            MinimapSide::Right => (base_left, mm_rect.min_x().max(base_left)),
            MinimapSide::Left => (mm_rect.max_x().min(base_right), base_right),
        }
    }

    pub(crate) fn effective_wrap_columns(
        &self,
        bounds: Rect,
        gutter_w: f32,
        font: &FontMetrics,
    ) -> Option<usize> {
        if self.word_wrap == WordWrapMode::Off {
            *self.last_effective_wrap_cols.lock() = None;
            return None;
        }
        let (code_min_x, code_right) = self.code_horizontal_span(bounds, gutter_w);
        let text_area_x = code_min_x + 8.0;
        let avail_w = code_right - text_area_x;
        let viewport_cols = if avail_w.is_finite()
            && avail_w > 0.0
            && font.char_width.is_finite()
            && font.char_width > 0.0
        {
            (avail_w / font.char_width).floor().max(1.0) as usize
        } else {
            1
        };
        let configured = self.word_wrap_column.max(1);
        let cols = match self.word_wrap {
            WordWrapMode::Off => unreachable!(),
            WordWrapMode::On => viewport_cols,
            WordWrapMode::WordWrapColumn => configured,
            WordWrapMode::Bounded => viewport_cols.min(configured).max(1),
        };
        *self.last_effective_wrap_cols.lock() = Some(cols);
        Some(cols)
    }

    /// Minimap hit-test zone (ignoring `MinimapAutohide::Mouseover` visibility so hovering
    /// over the edge can reveal an autohidden minimap).
    fn minimap_hover_zone_with_gutter(&self, bounds: Rect, gutter_w: f32) -> Option<Rect> {
        if !self.minimap_enabled
            || !self.minimap_state.enabled
            || !self.minimap_width.is_finite()
            || self.minimap_width <= 0.0
            || !gutter_w.is_finite()
            || gutter_w < 0.0
            || !bounds.is_finite_positive()
            || bounds.width() < gutter_w + self.minimap_width + 80.0
        {
            return None;
        }
        let x = match self.minimap_state.side {
            // The scrollbar and overview ruler keep the right edge, past the minimap.
            MinimapSide::Right => bounds.max_x() - VERTICAL_SCROLLBAR_W - self.minimap_width,
            MinimapSide::Left => bounds.min_x() + gutter_w,
        };
        Some(Rect::from_xywh(
            x,
            bounds.min_y(),
            self.minimap_width,
            bounds.height(),
        ))
    }

    pub fn minimap_rect_with_gutter(&self, bounds: Rect, gutter_w: f32) -> Option<Rect> {
        let is_visible = self.minimap_enabled
            && self.minimap_state.enabled
            && match self.minimap_state.autohide {
                MinimapAutohide::Always => true,
                MinimapAutohide::Mouseover => {
                    self.minimap_state.hovered || self.minimap_dragging || self.minimap_state.dragging
                }
            };
        if !is_visible {
            return None;
        }
        self.minimap_hover_zone_with_gutter(bounds, gutter_w)
    }

    pub fn minimap_rect(&self, bounds: Rect) -> Option<Rect> {
        self.minimap_rect_with_gutter(bounds, self.gutter_width(&FontMetrics::default_monospace()))
    }

    /// Returns the appropriate mouse cursor shape for `pos` within `bounds`.
    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect, font: &FontMetrics) -> CursorShape {
        if !bounds.is_finite_positive()
            || !pos.x.is_finite()
            || !pos.y.is_finite()
            || !bounds.contains(pos)
        {
            return CursorShape::Default;
        }
        if self.minimap_dragging || self.scrollbar_dragging.is_some() {
            return CursorShape::Default;
        }
        if self.context_menu.is_visible
            && (self.context_menu.hit_test_item(pos, bounds).is_some()
                || (*self.context_menu.last_bounds.lock()).is_some_and(|r| r.contains(pos)))
        {
            return CursorShape::Pointer;
        }
        if self.find_replace.is_visible {
            if let Some(target) = self.find_replace.hit_test(pos, bounds, font) {
                return match target {
                    FindReplaceClickTarget::FindInput | FindReplaceClickTarget::ReplaceInput => {
                        CursorShape::Text
                    }
                    FindReplaceClickTarget::Widget => CursorShape::Default,
                    _ => CursorShape::Pointer,
                };
            }
        }
        if self.rename_input.is_visible
            && (*self.rename_input.last_bounds.lock()).is_some_and(|r| r.contains(pos))
        {
            return CursorShape::Text;
        }
        if self.autocomplete.is_visible
            && (*self.autocomplete.last_bounds.lock()).is_some_and(|r| r.contains(pos))
        {
            return CursorShape::Pointer;
        }
        if self.lsp_hover.is_some() {
            let hover_state = self.hover_surface.lock();
            if hover_state.last_bounds.is_some_and(|r| r.contains(pos)) {
                return hover_state.cursor_shape_at(pos);
            }
        }
        if self.peek_view.is_visible
            && (*self.peek_view.last_bounds.lock()).is_some_and(|r| r.contains(pos))
        {
            return CursorShape::Default;
        }

        let gutter_w = self.gutter_width(font);
        if self
            .vertical_scrollbar_rect(bounds, gutter_w)
            .is_some_and(|r| r.contains(pos))
            || self
                .horizontal_scrollbar_rect(bounds, gutter_w, font)
                .is_some_and(|r| r.contains(pos))
            || self
                .minimap_rect_with_gutter(bounds, gutter_w)
                .is_some_and(|r| r.contains(pos))
        {
            return CursorShape::Default;
        }
        if pos.x < bounds.min_x() + gutter_w {
            return CursorShape::Default;
        }
        CursorShape::Text
    }

    /// Convenience wrapper for [`Self::cursor_shape_at`] using the last rendered font metrics.
    pub fn cursor_shape_at_point(&self, pos: Point, bounds: Rect) -> CursorShape {
        let font = self
            .last_render_bounds
            .lock()
            .as_ref()
            .map(|(_, f)| f.clone())
            .unwrap_or_else(FontMetrics::default_monospace);
        self.cursor_shape_at(pos, bounds, &font)
    }

    pub fn accessibility_help_text(&self) -> String {
        format!(
            "RustCode Accessibility Help: Alt+F1 opens this help. Arrow keys move cursor, Tab indents or switches Find inputs, Ctrl+F finds, Ctrl+H replaces, Ctrl+Shift+P opens Command Palette. Setting editor.accessibilitySupport is currently {:?}.",
            self.accessibility_support
        )
    }

    fn primary_caret_rect_inner(
        &self,
        bounds: Rect,
        font: &FontMetrics,
        include_ime_preedit: bool,
    ) -> Option<Rect> {
        if !bounds.is_finite_positive() || !font.is_finite() || font.line_height <= 0.0 {
            return None;
        }
        let buf = self.buffer.read();
        let gutter_w = self.gutter_width(font);
        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, font);
        let primary_pos = self.primary_position();
        let (total_rows, vis_row, caret_rel_x) = self.with_visual_layout(&buf, max_wrap_cols, |visual| {
            let total_rows = visual.total_rows().max(1);
            let (vis_row, _vis_col) =
                visual.buffer_pos_to_visual(primary_pos, &buf, &self.folding_model);
            let caret_rel_x = if let Some(seg) = visual.segment_at(vis_row, &buf) {
                let line_content = buf.get_line_content(seg.buffer_line).unwrap_or_default();
                let seg_slice = line_content
                    .get(seg.byte_start..seg.byte_end)
                    .unwrap_or_default();
                let rel_col = if primary_pos.line == seg.buffer_line {
                    primary_pos.column.saturating_sub(seg.utf16_start)
                } else {
                    seg.utf16_end.saturating_sub(seg.utf16_start)
                };
                seg.wrapped_indent_cols as f32 * font.char_width
                    + font.line_utf16_col_x(seg_slice, rel_col, self.tab_size)
            } else {
                0.0
            };
            (total_rows, vis_row, caret_rel_x)
        });
        let max_scroll_top = total_rows.saturating_sub(1) as f32;
        let scroll_top = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll_top)
        } else {
            0.0
        };
        let scroll_left = if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded)
            || !self.scroll_left.is_finite()
        {
            0.0
        } else {
            self.scroll_left.clamp(0.0, MAX_SCROLL_LEFT_COLS)
        };
        let preedit_w = if include_ime_preedit {
            self.ime_composition
                .as_ref()
                .filter(|c| !c.text.is_empty())
                .map_or(0.0, |c| {
                    let (_, sel_end) = c.selection_range();
                    font.line_prefix_width(&c.text, sel_end, self.tab_size)
                })
        } else {
            0.0
        };

        let (code_min_x, _) = self.code_horizontal_span(bounds, gutter_w);
        let text_area_x = code_min_x + 8.0;
        let raw_x = text_area_x - scroll_left * font.char_width + caret_rel_x + preedit_w;
        let raw_y = bounds.min_y() + (vis_row as f32 - scroll_top) * font.line_height;
        let x = raw_x.clamp(bounds.min_x(), (bounds.max_x() - 2.0).max(bounds.min_x()));
        let y = raw_y.clamp(
            bounds.min_y(),
            (bounds.max_y() - font.line_height).max(bounds.min_y()),
        );
        Some(Rect::from_xywh(
            x,
            y,
            font.char_width.max(2.0),
            font.line_height.max(1.0),
        ))
    }

    /// Logical screen-space bounding rectangle of the primary cursor caret within `bounds`.
    /// Works even when the editor is temporarily unfocused (e.g. triggered via Command Palette)
    /// or while the Find & Replace widget is open.
    pub fn primary_cursor_rect(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        self.primary_caret_rect_inner(bounds, font, false)
    }

    /// Anchor point (bottom-left of the primary cursor caret, clamped inside `bounds`) for
    /// positioning keyboard-invoked overlays such as `editor.action.showContextMenu` (`Shift+F10`).
    pub fn primary_cursor_screen_position(
        &self,
        bounds: Rect,
        font: &FontMetrics,
    ) -> Option<Point> {
        self.primary_cursor_rect(bounds, font)
            .map(|r| Point::new(r.min_x(), r.max_y().min(bounds.max_y())))
    }

    /// Cached variant of [`Self::primary_cursor_screen_position`] using the most recent render
    /// bounds and font metrics.
    pub fn last_primary_cursor_screen_position(&self) -> Option<Point> {
        let guard = self.last_render_bounds.lock();
        let (bounds, font) = guard.as_ref()?;
        self.primary_cursor_screen_position(*bounds, font)
    }

    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_focused || !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        if self.find_replace.is_visible {
            return self.find_replace.ime_cursor_area(bounds, font);
        }
        self.primary_caret_rect_inner(bounds, font, true)
    }

    pub fn last_ime_cursor_area(&self) -> Option<Rect> {
        let guard = self.last_render_bounds.lock();
        let (bounds, font) = guard.as_ref()?;
        self.ime_cursor_area(*bounds, font)
    }

    pub fn accessibility_node(&self, id: &str, bounds: Rect, font: &FontMetrics) -> AccessibleNode {
        let safe_bounds = if bounds.is_finite() {
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), bounds.height())
        } else {
            Rect::zero()
        };

        let (name, lang_id, is_dirty) = if let Some(doc) = &self.document {
            let d = doc.read();
            let file_name = d
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| "Text Editor".to_string());
            (file_name, d.language_id.clone(), d.is_dirty)
        } else {
            ("Text Editor".to_string(), "plaintext".to_string(), false)
        };

        let pos = self.primary_position();
        let primary_sel = self.cursor_state.primary();

        let (line_count, visible_text, text_selection, current_line_text) = {
            let buf = self.buffer.read();
            let count = buf.line_count().max(1);
            let cur_line = buf.get_line_content(pos.line).unwrap_or_default();

            if self.accessibility_support == AccessibilitySupport::Off {
                (count, String::new(), None, cur_line)
            } else {
                let visible_rows = if safe_bounds.height() > 0.0
                    && font.is_finite()
                    && font.line_height > 0.0
                {
                    ((safe_bounds.height() / font.line_height).ceil() as usize).clamp(1, 200)
                } else {
                    40
                };
                let scroll_top_line = if self.scroll_top.is_finite() && self.scroll_top > 0.0 {
                    (self.scroll_top.floor() as usize).min(count.saturating_sub(1))
                } else {
                    0
                };
                let mut start_line = scroll_top_line.min(pos.line);
                let mut end_line = (scroll_top_line.saturating_add(visible_rows))
                    .max(pos.line.saturating_add(1))
                    .min(count);
                // Keep window bounded around caret if viewport is very tall or scrolled far away
                if end_line.saturating_sub(start_line) > 200 {
                    start_line = pos.line.saturating_sub(80);
                    end_line = (pos.line + 120).min(count);
                }

                let mut window = String::new();
                let mut line_offsets: Vec<(usize, usize, String)> =
                    Vec::with_capacity(end_line.saturating_sub(start_line));
                const MAX_WINDOW_BYTES: usize = 8192;
                for l in start_line..end_line {
                    let content = buf.get_line_content(l).unwrap_or_default();
                    let sep = if l > start_line { 1 } else { 0 };
                    if window.len() + sep + content.len() > MAX_WINDOW_BYTES && !line_offsets.is_empty()
                    {
                        break;
                    }
                    if sep > 0 {
                        window.push('\n');
                    }
                    let line_start_byte = window.len();
                    if window.len() + content.len() > MAX_WINDOW_BYTES {
                        let mut take = MAX_WINDOW_BYTES.saturating_sub(window.len());
                        while take > 0 && !content.is_char_boundary(take) {
                            take -= 1;
                        }
                        let clipped = &content[..take];
                        window.push_str(clipped);
                        line_offsets.push((l, line_start_byte, clipped.to_string()));
                        break;
                    } else {
                        window.push_str(&content);
                        line_offsets.push((l, line_start_byte, content));
                    }
                }

                let pos_to_window_byte = |p: Position| -> usize {
                    if let Some((_, start_b, lstr)) =
                        line_offsets.iter().find(|(li, _, _)| *li == p.line)
                    {
                        start_b + utf16_col_to_byte_offset(lstr, p.column)
                    } else if p.line < start_line {
                        0
                    } else {
                        window.len()
                    }
                };
                let anchor = pos_to_window_byte(primary_sel.anchor);
                let focus = pos_to_window_byte(primary_sel.active);
                (
                    count,
                    window,
                    Some(AccessibleTextSelection { anchor, focus }),
                    cur_line,
                )
            }
        };

        let dirty_suffix = if is_dirty { ", modified" } else { "" };
        let description = format!(
            "Ln {}, Col {}, {} lines, {}{}",
            pos.line + 1,
            pos.column + 1,
            line_count,
            lang_id,
            dirty_suffix
        );

        let mut node = AccessibleNode::new(id, AccessibleRole::TextEditor, name, safe_bounds)
            .with_description(description)
            .with_state(AccessibleState::default().with_focused(self.is_focused))
            .with_actions(["focus", "edit", "scroll"]);
        if self.accessibility_support != AccessibilitySupport::Off {
            node = node.with_value(visible_text);
            if let Some(sel) = text_selection {
                node = node.with_text_selection(sel.anchor, sel.focus);
            }
        }

        // Polite live region announcing cursor-line changes when accessibility support is enabled
        if self.accessibility_support != AccessibilitySupport::Off {
            let announcement = {
                let mut guard = self.a11y_line_state.lock();
                let next_msg = match guard.as_ref() {
                    Some((prev_line, prev_msg)) if *prev_line == pos.line => prev_msg.clone(),
                    Some(_) => format!("Line {}: {}", pos.line + 1, current_line_text),
                    None => String::new(),
                };
                *guard = Some((pos.line, next_msg.clone()));
                next_msg
            };
            if !announcement.is_empty() {
                let live_bounds = Rect::from_xywh(
                    safe_bounds.min_x(),
                    safe_bounds.min_y(),
                    // 1x1 live region: announced by screen readers, never hit-tested.
                    1.0,
                    1.0,
                );
                node.add_child(
                    AccessibleNode::new(
                        format!("{}-live-line", id),
                        AccessibleRole::StaticText,
                        announcement,
                        live_bounds,
                    )
                    .with_live(AccessibleLive::Polite),
                );
            }
        }

        if let Some(mm_rect) = self.minimap_rect_with_gutter(safe_bounds, self.gutter_width(font)) {
            let max_line = line_count.max(1);
            let safe_scroll_top = if self.scroll_top.is_finite() {
                self.scroll_top.max(0.0)
            } else {
                0.0
            };
            let buf_scroll_top = if self.word_wrap == WordWrapMode::Off && !self.folding_model.has_collapsed() {
                safe_scroll_top
            } else {
                let gutter_w = self.gutter_width(font);
                let max_cols = self.effective_wrap_columns(safe_bounds, gutter_w, font);
                let buf = self.buffer.read();
                self.with_visual_layout(&buf, max_cols, |visual| {
                    visual.visual_scroll_to_buffer_scroll(safe_scroll_top)
                })
            };
            let cur_top = (buf_scroll_top.floor() as usize)
                .saturating_add(1)
                .min(max_line);
            node.add_child(
                AccessibleNode::new(
                    format!("{}-minimap", id),
                    AccessibleRole::ScrollBar,
                    "Minimap",
                    mm_rect,
                )
                .with_value(format!("Line {} of {}", cur_top, max_line))
                .with_description("Editor minimap scrollbar")
                .with_action("scroll"),
            );
        }

        if self.autocomplete.is_visible {
            if let Some(pop_bounds) = *self.autocomplete.last_bounds.lock() {
                if pop_bounds.is_finite() {
                    node.add_child(
                        AccessibleNode::new(
                            format!("{}-autocomplete", id),
                            AccessibleRole::List,
                            "Autocomplete Suggestions",
                            pop_bounds,
                        )
                        .with_action("select"),
                    );
                }
            }
        }

        if self.find_replace.is_visible {
            node.state.focused = false;
            node.add_child(self.find_replace.accessibility_node(id, safe_bounds, font));
        }

        node
    }

    pub fn set_document(&mut self, doc: Arc<RwLock<TextDocument>>) {
        let (buf_arc, lang_id, doc_eol, doc_read_only, alt_ver, saved_alt) = {
            let d = doc.read();
            (
                d.buffer.clone(),
                d.language_id.clone(),
                d.eol,
                d.is_read_only,
                d.alternative_version_id,
                d.saved_alternative_version_id,
            )
        };
        if !Arc::ptr_eq(&self.buffer, &buf_arc) {
            self.selection_anchor_offset = None;
            self.hovered_selection_anchor = false;
        }
        self.buffer = buf_arc;
        self.document = Some(doc);
        self.language_id = Some(lang_id.clone());
        self.eol = doc_eol;
        self.is_read_only = doc_read_only;
        if !self.undo_stack.can_undo() && !self.undo_stack.can_redo() {
            self.undo_stack.reset_to_state(alt_ver, saved_alt);
        } else if saved_alt == 0 && self.undo_stack.current_state_id() == 0 {
            self.undo_stack.mark_saved();
        }
        let is_large = self.is_large_file();
        if !is_large {
            let buf = self.buffer.read();
            self.folding_model.compute_from_buffer(&buf, Some(&lang_id));
        } else {
            self.folding_model.collapsed.clear();
        }
        #[cfg(feature = "desktop")]
        {
            *self.ts_text_cache.lock() = None;
            if !is_large {
                if let Some(sh) = self.syntax_highlighter.lock().as_mut() {
                    if sh.has_tree_sitter() {
                        let text_snapshot = self.buffer.read().to_string();
                        if sh.enable_tree_sitter(&lang_id, &text_snapshot) {
                            *self.ts_text_cache.lock() = Some(text_snapshot);
                        }
                    }
                }
            }
        }
        self.refresh_merge_conflicts();
    }

    /// Synchronize editor undo history and EOL after the backing `TextDocument` buffer was
    /// replaced externally (e.g., disk reload, revert, or workspace search/replace).
    pub fn sync_external_document_change(&mut self) {
        let (alt_ver, saved_alt, doc_eol) = if let Some(doc) = &self.document {
            let d = doc.read();
            (
                d.alternative_version_id,
                d.saved_alternative_version_id,
                d.eol,
            )
        } else {
            (0, 0, self.eol)
        };
        self.eol = doc_eol;
        self.undo_stack.reset_to_state(alt_ver, saved_alt);
        self.cursor_undo_snapshots.clear();
        self.cursor_redo_snapshots.clear();
    }

    pub fn is_large_file(&self) -> bool {
        let buf = self.buffer.read();
        buf.len() >= self.large_file_byte_threshold
            || buf.line_count() >= self.large_file_line_threshold
    }

    pub fn set_language_config(&mut self, cfg: Option<LanguageConfiguration>) {
        let markers = cfg
            .as_ref()
            .and_then(|c| c.folding.as_ref())
            .and_then(|f| f.markers.as_ref());
        let markers_changed = !self.folding_model.has_same_language_folding_markers(markers);
        if markers_changed {
            self.folding_model.set_language_folding_markers(markers);
        }
        self.language_config = cfg;
        if markers_changed && !self.is_large_file() {
            let lang = self.detected_language_id();
            let buf = self.buffer.read();
            self.folding_model.recompute(&buf, lang.as_deref());
            self.bump_folding_layout_epoch();
        }
    }

    /// Register a custom/extension [`LanguageConfiguration`] directly onto this editor view.
    pub fn register_language_config(&mut self, cfg: LanguageConfiguration) {
        self.set_language_config(Some(cfg));
    }

    /// Configure workspace context used by snippet `$WORKSPACE_FOLDER` / `$WORKSPACE_NAME` variables.
    pub fn set_workspace_context(
        &mut self,
        folder: Option<std::path::PathBuf>,
        name: Option<String>,
    ) {
        self.workspace_folder = folder;
        self.workspace_name = name;
    }

    /// Load user or extension VS Code snippet JSON (JSONC supported) for `language_id`.
    pub fn load_user_snippets_json(
        &mut self,
        language_id: &str,
        json_str: &str,
    ) -> Result<usize, String> {
        self.snippet_registry.load_vscode_json(language_id, json_str)
    }

    /// Load global/project `.code-snippets` JSON into this editor's snippet registry.
    pub fn load_global_snippets_json(&mut self, json_str: &str) -> Result<usize, String> {
        self.snippet_registry.load_global_snippets_json(json_str)
    }

    /// Register a `completionItem/resolve` callback hook on this editor's autocomplete widget.
    pub fn set_completion_resolve_hook(&mut self, hook: CompletionResolveHook) {
        self.autocomplete.set_resolve_hook(hook);
    }

    /// Enable or disable automatic quick suggestions while typing identifiers.
    pub fn set_quick_suggestions_enabled(&mut self, enabled: bool) {
        self.quick_suggestions_enabled = enabled;
    }

    pub fn with_quick_suggestions(mut self, enabled: bool) -> Self {
        self.quick_suggestions_enabled = enabled;
        self
    }

    /// Set sticky-scroll hierarchical LSP `DocumentSymbol` scopes.
    pub fn set_sticky_scroll_lsp_symbols(&mut self, symbols: Vec<StickyScrollSymbol>) {
        self.sticky_scroll_model.set_lsp_symbols(symbols);
    }

    /// Set sticky-scroll AST outline scopes.
    pub fn set_sticky_scroll_ast_symbols(&mut self, symbols: Vec<StickyScrollSymbol>) {
        self.sticky_scroll_model.set_ast_symbols(symbols);
    }

    /// Clear sticky-scroll LSP/AST symbols (falling back to indentation/syntax scanner).
    pub fn clear_sticky_scroll_symbols(&mut self) {
        self.sticky_scroll_model.clear_symbols();
    }

    /// Detect canonical VS Code language ID from `path` (handling filenames like `Dockerfile`,
    /// `Makefile`, `CMakeLists.txt`, `.gitignore`, `.env`, `Cargo.lock`, `Jenkinsfile`, and
    /// distinct extensions `.jsx`/`.tsx`/`.jsonc`/`.scss`/`.less`) and apply language + config.
    pub fn set_language_for_path(
        &mut self,
        path: &std::path::Path,
        theme: ColorTheme,
        registry: &GrammarRegistry,
    ) {
        let lang_id = rustcode_base::map_path_to_lang_id(&path.to_string_lossy());
        self.set_language(lang_id, theme, registry);
    }

    pub fn set_sticky_scroll_enabled(&mut self, enabled: bool) {
        self.sticky_scroll_enabled = enabled;
    }

    /// Apply `editor.multiCursorModifier` (`"ctrlCmd"` or `"alt"`).
    pub fn set_multi_cursor_modifier_ctrl(&mut self, ctrl: bool) {
        self.multi_cursor_modifier_ctrl = ctrl;
    }

    /// Apply `editor.columnSelection`.
    pub fn set_column_selection(&mut self, enabled: bool) {
        self.column_selection = enabled;
    }

    pub fn set_sticky_scroll_max_lines(&mut self, max_lines: usize) {
        self.sticky_scroll_max_lines = max_lines.clamp(1, 20);
    }

    pub fn set_bracket_pair_colorization(&mut self, enabled: bool) {
        self.bracket_color_config.enabled = enabled;
    }

    pub fn set_bracket_pair_guides(&mut self, enabled: bool) {
        self.bracket_color_config.guides_enabled = enabled;
    }

    pub fn set_language(&mut self, lang_id: &str, theme: ColorTheme, registry: &GrammarRegistry) {
        let resolved_lang: String = if registry.has_language(lang_id) {
            lang_id.to_string()
        } else if let Some(by_name) = rustcode_base::map_filename_to_lang_id(lang_id) {
            by_name.to_string()
        } else if lang_id.contains('.') || lang_id.contains('/') || lang_id.contains('\\') {
            rustcode_base::map_path_to_lang_id(lang_id).to_string()
        } else {
            lang_id.to_string()
        };
        let lang_ref = resolved_lang.as_str();
        self.language_id = Some(resolved_lang.clone());
        // Always load extension-registered or built-in LanguageConfiguration for the active language.
        self.language_config = registry.language_config(lang_ref);
        self.folding_model.set_language_folding_markers(
            self.language_config
                .as_ref()
                .and_then(|c| c.folding.as_ref())
                .and_then(|f| f.markers.as_ref()),
        );
        #[allow(unused_mut)]
        let mut sh = SyntaxHighlighter::for_language(lang_ref, theme, registry);
        let buf = self.buffer.read();
        let is_large = buf.len() >= self.large_file_byte_threshold
            || buf.line_count() >= self.large_file_line_threshold;
        #[cfg(feature = "desktop")]
        {
            *self.ts_text_cache.lock() = None;
            if !is_large {
                let ts_lang = if lang_ref == "typescriptreact" {
                    "tsx"
                } else if lang_ref == "javascriptreact" {
                    "javascript"
                } else {
                    self.document
                        .as_ref()
                        .and_then(|d| d.read().path.clone())
                        .and_then(|p| {
                            p.extension()
                                .and_then(|e| e.to_str())
                                .map(|e| e.eq_ignore_ascii_case("tsx"))
                        })
                        .filter(|&is_tsx| is_tsx)
                        .map(|_| "tsx")
                        .unwrap_or(lang_ref)
                };
                let initial_text = buf.to_string();
                if sh.enable_tree_sitter(ts_lang, &initial_text) {
                    *self.ts_text_cache.lock() = Some(initial_text);
                }
            }
        }
        *self.syntax_highlighter.lock() = Some(sh);
        if !is_large {
            self.folding_model.compute_from_buffer(&buf, Some(lang_ref));
        } else {
            self.folding_model = FoldingModel::new();
        }
        self.bump_folding_layout_epoch();
    }

    pub fn set_theme(&mut self, theme: ColorTheme) {
        if let Some(sh) = self.syntax_highlighter.lock().as_mut() {
            sh.set_theme(theme);
        }
    }

    pub fn with_clipboard_callbacks(
        mut self,
        read_fn: ClipboardReadFn,
        write_fn: ClipboardWriteFn,
    ) -> Self {
        self.set_clipboard_callbacks(read_fn, write_fn);
        self
    }

    pub fn set_clipboard_callbacks(
        &mut self,
        read_fn: ClipboardReadFn,
        write_fn: ClipboardWriteFn,
    ) {
        self.clipboard_read = Some(read_fn);
        self.clipboard_write = Some(write_fn);
    }

    pub fn set_tab_size(&mut self, tab_size: usize) {
        let clamped = tab_size.clamp(1, 16);
        if self.tab_size != clamped {
            self.tab_size = clamped;
            self.invalidate_visual_layout();
        }
    }

    pub fn set_insert_spaces(&mut self, insert_spaces: bool) {
        self.insert_spaces = insert_spaces;
    }

    /// Apply `editor.tabSize` and `editor.insertSpaces` from the settings, overlaid, when
    /// `detect` (`editor.detectIndentation`) is on, by what the document's own text shows,
    /// as VS Code does when it opens a file. The guess is made once per document. An
    /// indentation picked by hand is kept.
    pub fn apply_indentation_settings(&mut self, tab_size: usize, insert_spaces: bool, detect: bool) {
        if self.indentation_chosen_by_hand {
            return;
        }
        let (mut tab_size, mut insert_spaces) = (tab_size, insert_spaces);
        if detect {
            let buffer = &self.buffer;
            let guess = *self
                .detected_indentation
                .get_or_insert_with(|| guess_indentation(&buffer.read()));
            match guess {
                Some((true, size)) => {
                    insert_spaces = true;
                    tab_size = size;
                }
                Some((false, _)) => insert_spaces = false,
                None => {}
            }
        }
        self.set_tab_size(tab_size);
        self.set_insert_spaces(insert_spaces);
    }

    /// Set the indentation as the user picked it; later settings syncs keep it.
    pub fn set_indentation_by_hand(&mut self, insert_spaces: Option<bool>, tab_size: Option<usize>) {
        self.indentation_chosen_by_hand = true;
        if let Some(spaces) = insert_spaces {
            self.set_insert_spaces(spaces);
        }
        if let Some(size) = tab_size {
            self.set_tab_size(size);
        }
    }

    pub fn set_auto_closing_brackets(&mut self, enabled: bool) {
        self.auto_closing_brackets = enabled;
    }

    pub fn indent_unit(&self) -> String {
        if self.insert_spaces {
            " ".repeat(self.tab_size.max(1))
        } else {
            "\t".to_string()
        }
    }

    pub fn set_lsp_hover(&mut self, hover: Option<LspHoverInfo>, mouse_pt: Option<Point>) {
        let changed = self.lsp_hover.as_ref().map(|h| h.contents.as_str())
            != hover.as_ref().map(|h| h.contents.as_str());
        self.lsp_hover = hover;
        if changed {
            *self.hover_surface.lock() = MarkdownSurfaceState::default();
        }
        if let Some(pt) = mouse_pt {
            self.hover_position = Some(pt);
        }
    }

    pub fn clear_lsp_hover(&mut self) {
        self.lsp_hover = None;
        *self.hover_surface.lock() = MarkdownSurfaceState::default();
    }

    pub fn set_semantic_tokens(&mut self, spans: Vec<SemanticTokenSpan>) {
        let overlay = crate::syntax::SemanticTokenOverlay::from_spans(spans);
        let mut guard = self.syntax_highlighter.lock();
        if let Some(sh) = guard.as_mut() {
            sh.set_semantic_tokens(overlay);
        } else {
            let registry = GrammarRegistry::new();
            let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
            let lang = self.language_id.as_deref().unwrap_or("plaintext");
            let mut sh = SyntaxHighlighter::for_language(lang, theme, &registry);
            sh.set_semantic_tokens(overlay);
            *guard = Some(sh);
        }
    }

    pub fn clear_semantic_tokens(&mut self) {
        if let Some(sh) = self.syntax_highlighter.lock().as_mut() {
            sh.clear_semantic_tokens();
        }
    }

    /// Replace the language inlay hints. Colour decorators are kept: they come from the
    /// colour provider, not the inlay hint provider.
    pub fn set_inlay_hints(&mut self, hints: Vec<EditorInlayHint>) {
        self.inlay_hints.retain(|h| h.color_swatch.is_some());
        self.inlay_hints
            .extend(hints.into_iter().filter(|h| h.color_swatch.is_none()));
    }

    /// Replace the colour decorators (`editor.colorDecorators`): a small box of each
    /// colour drawn before the colour value, given as its position and RGBA bytes.
    pub fn set_color_decorators(&mut self, colors: Vec<(Position, [u8; 4])>) {
        self.inlay_hints.retain(|h| h.color_swatch.is_none());
        self.inlay_hints.extend(
            colors
                .into_iter()
                .map(|(pos, rgba)| EditorInlayHint::color_swatch(pos, rgba)),
        );
    }

    /// The colour decorators currently shown, as positions and RGBA bytes.
    pub fn color_decorators(&self) -> Vec<(Position, [u8; 4])> {
        self.inlay_hints
            .iter()
            .filter_map(|h| h.color_swatch.map(|c| (h.position, c)))
            .collect()
    }

    pub fn set_code_lenses(&mut self, lenses: Vec<EditorCodeLens>) {
        self.code_lenses = lenses;
    }

    pub fn set_inline_blame_enabled(&mut self, enabled: bool) {
        self.inline_blame_enabled = enabled;
    }

    pub fn set_blame_annotations(&mut self, annotations: HashMap<usize, String>) {
        self.blame_annotations = annotations;
    }

    pub fn set_decoration_type(&mut self, key: impl Into<String>, options: DecorationTypeOptions) {
        self.decoration_model.register_type_options(key, options);
    }

    pub fn remove_decoration_type(&mut self, key: &str) {
        self.decoration_model.remove_type(key);
    }

    pub fn set_decorations(&mut self, key: impl Into<String>, items: Vec<EditorDecorationItem>) {
        self.decoration_model.set_type_decorations(key, items);
    }

    pub fn clear_all_decorations(&mut self) {
        self.decoration_model.clear_all();
    }

    pub fn decorations_for_type(&self, key: &str) -> &[EditorDecorationItem] {
        self.decoration_model.type_decorations(key)
    }

    pub fn active_decoration_count(&self) -> usize {
        self.decoration_model.typed_decoration_count() + self.decoration_model.len()
    }

    pub fn set_comment_threads(&mut self, threads: Vec<EditorCommentThread>) {
        self.comment_threads = threads;
    }

    pub fn comment_threads(&self) -> &[EditorCommentThread] {
        &self.comment_threads
    }

    /// Reveal `range` in the editor viewport.
    ///
    /// `reveal_type` follows VS Code `TextEditorRevealType`:
    /// - `0`: Default (minimal scroll)
    /// - `1`: InCenter
    /// - `2`: InCenterIfOutsideViewport
    /// - `3`: AtTop
    pub fn reveal_range(&mut self, range: Range, reveal_type: u8) {
        let cached = self.last_render_bounds.lock().clone();
        let (viewport_lines, viewport_cols, max_wrap_cols) = match cached {
            Some((bounds, font))
                if bounds.is_finite_positive()
                    && font.is_finite()
                    && font.line_height > 0.0
                    && font.char_width > 0.0 =>
            {
                let gutter_w = self.gutter_width(&font);
                let wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                let (code_min_x, code_max_x) = self.code_horizontal_span(bounds, gutter_w);
                let code_area_w = (code_max_x - code_min_x).max(0.0);
                let vis_lines = (bounds.height() / font.line_height).max(1.0);
                let vis_cols = ((code_area_w - 8.0).max(0.0) / font.char_width).max(1.0);
                (vis_lines, vis_cols, wrap_cols)
            }
            _ => {
                let wrap_cols = match self.word_wrap {
                    WordWrapMode::WordWrapColumn => Some(self.word_wrap_column.max(1)),
                    _ => None,
                };
                (30.0_f32, 80.0_f32, wrap_cols)
            }
        };

        let (target_start_row, target_end_row, target_col, max_scroll_top) = {
            let buf = self.buffer.read();
            let s_raw = clamp_position_to_buffer(&buf, range.start);
            let e_raw = clamp_position_to_buffer(&buf, range.end);
            let (s_pos, e_pos) = if s_raw <= e_raw {
                (s_raw, e_raw)
            } else {
                (e_raw, s_raw)
            };
            self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                let total_rows = visual.total_rows().max(1);
                let max_st = total_rows.saturating_sub(1) as f32;
                let (s_row, s_col) = visual.buffer_pos_to_visual(s_pos, &buf, &self.folding_model);
                let (e_row, _) = visual.buffer_pos_to_visual(e_pos, &buf, &self.folding_model);
                (s_row as f32, e_row as f32, s_col as f32, max_st)
            })
        };

        let cur_top = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll_top)
        } else {
            0.0
        };
        let target_mid = (target_start_row + target_end_row) * 0.5;
        let is_outside =
            target_start_row < cur_top || target_end_row >= cur_top + viewport_lines;

        let next_top = match reveal_type {
            1 => target_mid - viewport_lines * 0.5,
            2 => {
                if is_outside {
                    target_mid - viewport_lines * 0.5
                } else {
                    cur_top
                }
            }
            3 => target_start_row,
            _ => {
                if target_start_row < cur_top {
                    target_start_row
                } else if target_end_row >= cur_top + viewport_lines {
                    (target_end_row - viewport_lines + 1.0)
                        .max(0.0)
                        .min(target_start_row)
                } else {
                    cur_top
                }
            }
        };
        self.scroll_top = next_top.clamp(0.0, max_scroll_top);
        self.scroll_target = None;

        if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded) {
            self.scroll_left = 0.0;
        } else {
            let cur_left = if self.scroll_left.is_finite() {
                self.scroll_left.max(0.0)
            } else {
                0.0
            };
            if target_col < cur_left {
                self.scroll_left = target_col.max(0.0);
            } else if target_col >= cur_left + viewport_cols {
                self.scroll_left = (target_col - viewport_cols + 4.0).max(0.0);
            }
        }
    }

    /// Scroll the least amount that brings the primary cursor into view, as VS Code does after
    /// each cursor move or edit made from the keyboard. Sideways, the caret is placed where
    /// the renderer draws it, so `End` in a very long line shows the end of the line.
    pub fn reveal_primary_cursor(&mut self) {
        let pos = self.primary_position();
        let left_before = self.scroll_left;
        // Rows (and wrapped segments) the same way as `revealRange`.
        self.reveal_range(Range::new(pos, pos), 0);
        if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded) {
            return;
        }
        self.scroll_left = left_before;
        let cached = self.last_render_bounds.lock().clone();
        let Some((bounds, font)) = cached else {
            return;
        };
        if !bounds.is_finite_positive()
            || !font.is_finite()
            || font.char_width.is_nan()
            || font.char_width <= 0.0
            || self.effective_wrap_columns(bounds, self.gutter_width(&font), &font).is_some()
        {
            return;
        }
        let char_w = font.char_width;
        let gutter_w = self.gutter_width(&font);
        let (code_min_x, code_max_x) = self.code_horizontal_span(bounds, gutter_w);
        let view_cols = (((code_max_x - code_min_x) - 8.0).max(0.0) / char_w).max(1.0);
        let caret_col = self.caret_x_offset(pos, &font) / char_w;
        if !caret_col.is_finite() {
            return;
        }
        let cur_left = if self.scroll_left.is_finite() {
            self.scroll_left.max(0.0)
        } else {
            0.0
        };
        let next = if caret_col < cur_left {
            (caret_col - 4.0).max(0.0)
        } else if caret_col + 1.0 > cur_left + view_cols {
            (caret_col - view_cols + 4.0).max(0.0)
        } else {
            cur_left
        };
        self.scroll_left = next.min(MAX_SCROLL_LEFT_COLS);
    }

    /// Insert a snippet at an optional explicit range (clamped to buffer bounds),
    /// or at the current primary selection when `location` is `None`.
    pub fn insert_snippet_at(&mut self, template: &str, location: Option<Range>) -> bool {
        if let Some(range) = location {
            let (start, end) = {
                let buf = self.buffer.read();
                let s = clamp_position_to_buffer(&buf, range.start);
                let e = clamp_position_to_buffer(&buf, range.end);
                if s <= e {
                    (s, e)
                } else {
                    (e, s)
                }
            };
            self.cursor_state.clear_secondary_cursors();
            *self.cursor_state.primary_mut() = Selection::new(start, end);
        }
        self.insert_snippet(template, None)
    }

    pub fn end_of_line(&self) -> EndOfLine {
        self.document
            .as_ref()
            .map_or(self.eol, |doc| doc.read().eol)
    }

    /// Update the editor's end-of-line sequence, converting all line endings in the underlying
    /// buffer through `UndoRedoStack` (so undo/redo and `is_dirty` remain completely consistent).
    /// Returns `true` when the EOL mode or buffer line endings changed.
    pub fn set_end_of_line(&mut self, eol: EndOfLine) -> bool {
        if self.is_read_only {
            return false;
        }
        let before_eol = self.end_of_line();
        let edits: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            let mut out = Vec::new();
            let mut prev_cr_off: Option<usize> = None;
            buf.visit_piece_bytes_in_range(0, buf.len(), |doc_off, bytes| {
                for (i, &b) in bytes.iter().enumerate() {
                    let abs = doc_off + i;
                    if b == b'\n' {
                        match (eol, prev_cr_off) {
                            (EndOfLine::Crlf, None) => {
                                out.push((abs, abs + 1, "\r\n".to_string()));
                            }
                            (EndOfLine::Lf, Some(cr_off)) if cr_off + 1 == abs => {
                                out.push((cr_off, abs + 1, "\n".to_string()));
                            }
                            _ => {}
                        }
                        prev_cr_off = None;
                    } else if b == b'\r' {
                        prev_cr_off = Some(abs);
                    } else {
                        prev_cr_off = None;
                    }
                }
                true
            });
            out
        };

        let mode_changed = before_eol != eol;
        if !mode_changed && edits.is_empty() {
            return false;
        }

        let pre_sels = self.cursor_state.selections.clone();
        self.eol = eol;
        if let Some(doc_arc) = &self.document {
            doc_arc.write().eol = eol;
        }

        if !edits.is_empty() {
            self.undo_stack.push_undo_stop();
            let applied = self.apply_offset_edits(edits);
            if applied {
                // Restore all cursors (clamped to the converted buffer) and attach EOL metadata to the undo snapshot.
                let restored: Vec<Selection> = {
                    let buf = self.buffer.read();
                    pre_sels
                        .iter()
                        .map(|sel| clamp_selection_to_buffer(&buf, sel))
                        .collect()
                };
                if !restored.is_empty() {
                    self.cursor_state.selections = restored.clone();
                    self.cursor_state.normalize_and_merge();
                }
                if let Some(Some(snap)) = self.cursor_undo_snapshots.last_mut() {
                    snap.pre_sels = pre_sels;
                    snap.post_sels = self.cursor_state.selections.clone();
                    snap.pre_eol = Some(before_eol);
                    snap.post_eol = Some(eol);
                }
            }
        } else {
            // Buffer has no line endings to convert, but EOL mode changed: update dirty state accurately.
            self.undo_stack.push_undo_stop();
            self.sync_document_dirty_state();
        }
        true
    }

    /// Replace primary + secondary cursor selections, clamping each endpoint to buffer bounds.
    pub fn set_selections_ranges(&mut self, ranges: Vec<(Position, Position)>) {
        if ranges.is_empty() {
            return;
        }
        let clamped: Vec<Selection> = {
            let buf = self.buffer.read();
            ranges
                .into_iter()
                .map(|(anchor, active)| {
                    Selection::new(
                        clamp_position_to_buffer(&buf, anchor),
                        clamp_position_to_buffer(&buf, active),
                    )
                })
                .collect()
        };
        self.cursor_state.selections = clamped;
        self.cursor_state.normalize_and_merge();
    }

    /// Restore vertical and horizontal scroll offsets, clamping safely to the current buffer bounds
    /// and cancelling any in-flight smooth-scroll animation.
    pub fn restore_scroll_position(&mut self, scroll_top: f32, scroll_left: f32) {
        let max_line = self.buffer.read().line_count().saturating_sub(1) as f32;
        self.scroll_top = if scroll_top.is_finite() {
            scroll_top.clamp(0.0, max_line)
        } else {
            0.0
        };
        self.scroll_left = if scroll_left.is_finite() {
            scroll_left.max(0.0)
        } else {
            0.0
        };
        self.scroll_target = None;
    }

    /// Incrementally refresh merge conflicts only when an edit touched conflict markers
    /// or active conflicts already exist. Strictly O(log n) when no conflict markers are present.
    fn refresh_merge_conflicts_for_edit(&mut self, min_line: usize, max_line: usize) {
        if self.merge_conflicts.is_empty() && self.merge_code_lenses.is_empty() {
            let marker_touched = {
                let buf = self.buffer.read();
                let line_count = buf.line_count();
                if line_count == 0 {
                    false
                } else {
                    let scan_start = min_line.saturating_sub(1);
                    let scan_end = max_line.saturating_add(1).min(line_count - 1);
                    let mut hit = false;
                    for l in scan_start..=scan_end {
                        if buf.line_starts_with(l, "<<<<<<<")
                            || buf.line_starts_with(l, "|||||||")
                            || buf.line_starts_with(l, "=======")
                            || buf.line_starts_with(l, ">>>>>>>")
                        {
                            hit = true;
                            break;
                        }
                    }
                    hit
                }
            };
            if !marker_touched {
                return;
            }
        }
        self.refresh_merge_conflicts();
    }

    /// Scan for Git merge conflict regions using zero-copy `PieceTable` scanning & bounded
    /// line chunks — never materializing the full buffer via `to_string()`.
    pub fn refresh_merge_conflicts(&mut self) {
        const MAX_CONFLICT_CHUNK_LINES: usize = 2048;
        const LARGE_FILE_CONFLICT_WINDOW_LINES: usize = 512;

        let is_large = self.is_large_file();
        let regions = {
            let buf = self.buffer.read();
            let total_len = buf.len();
            let line_count = buf.line_count();
            if total_len < 7 || line_count == 0 {
                Vec::new()
            } else {
                // On large files, restrict search to a window around cursor & viewport to remain O(viewport).
                let (scan_start_byte, scan_end_byte) = if is_large {
                    let focus_line = self
                        .primary_position()
                        .line
                        .min(line_count.saturating_sub(1));
                    let view_line = if self.scroll_top.is_finite() && self.scroll_top >= 0.0 {
                        (self.scroll_top.floor() as usize).min(line_count.saturating_sub(1))
                    } else {
                        focus_line
                    };
                    let min_l = focus_line
                        .min(view_line)
                        .saturating_sub(LARGE_FILE_CONFLICT_WINDOW_LINES);
                    let max_l = (focus_line.max(view_line) + LARGE_FILE_CONFLICT_WINDOW_LINES)
                        .min(line_count - 1);
                    let s = buf.get_line_offsets(min_l).map_or(0, |(st, _)| st);
                    let e = buf.get_line_offsets(max_l).map_or(total_len, |(_, en)| en);
                    (s, e)
                } else {
                    (0, total_len)
                };

                let mut found_regions: Vec<ConflictRegion> = Vec::new();
                let mut search_off = scan_start_byte;
                let mut next_id = 0usize;

                while search_off < scan_end_byte {
                    let Some(hit_off) = buf.find_bytes_in_range(search_off, scan_end_byte, b"<<<<<<<")
                    else {
                        break;
                    };
                    let (start_line, _) = buf.offset_to_position(hit_off);
                    let Some((ls, le)) = buf.get_line_offsets(start_line) else {
                        break;
                    };
                    if hit_off != ls {
                        search_off = le.max(hit_off + 7);
                        continue;
                    }

                    // Scan forward from `start_line` to the matching closing `>>>>>>>` marker (bounded).
                    let max_end_line =
                        (start_line + MAX_CONFLICT_CHUNK_LINES).min(line_count.saturating_sub(1));
                    let mut end_line = None;
                    let mut nesting = 0usize;
                    for l in start_line..=max_end_line {
                        if buf.line_starts_with(l, "<<<<<<<") {
                            nesting += 1;
                        } else if buf.line_starts_with(l, ">>>>>>>") {
                            nesting = nesting.saturating_sub(1);
                            if nesting == 0 {
                                end_line = Some(l);
                                break;
                            }
                        }
                    }

                    let Some(close_line) = end_line else {
                        // Unclosed marker; advance past this line so we can still find later conflicts.
                        search_off = le.max(hit_off + 7);
                        continue;
                    };

                    let chunk_end_off = buf
                        .get_line_offsets(close_line)
                        .map_or(total_len, |(_, end)| end);
                    let chunk_text = buf.get_range(ls, chunk_end_off);
                    let parsed = parse_merge_conflicts(&chunk_text);
                    for mut reg in parsed.regions {
                        reg.id = next_id;
                        next_id += 1;
                        reg.range = ConflictLineRange::new(
                            reg.range.start_line + start_line,
                            reg.range.end_line + start_line,
                        );
                        reg.header_line += start_line;
                        reg.base_marker_line = reg.base_marker_line.map(|l| l + start_line);
                        reg.separator_line += start_line;
                        reg.end_marker_line += start_line;
                        reg.current_range = ConflictLineRange::new(
                            reg.current_range.start_line + start_line,
                            reg.current_range.end_line + start_line,
                        );
                        reg.base_range = reg.base_range.map(|r| {
                            ConflictLineRange::new(
                                r.start_line + start_line,
                                r.end_line + start_line,
                            )
                        });
                        reg.incoming_range = ConflictLineRange::new(
                            reg.incoming_range.start_line + start_line,
                            reg.incoming_range.end_line + start_line,
                        );
                        found_regions.push(reg);
                    }
                    search_off = chunk_end_off.max(hit_off + 7);
                }
                found_regions
            }
        };

        if regions.is_empty() && self.merge_conflicts.is_empty() && self.merge_code_lenses.is_empty()
        {
            return;
        }
        self.set_merge_conflicts(regions);
    }

    pub fn set_merge_conflicts(&mut self, conflicts: Vec<ConflictRegion>) {
        let mut lenses = Vec::with_capacity(conflicts.len() * 4);
        for c in &conflicts {
            let cid = serde_json::json!(c.id);
            lenses.push(EditorCodeLens {
                line: c.header_line,
                title: "Accept Current Change".to_string(),
                command: Some("merge-conflict.accept.current".to_string()),
                arguments: vec![cid.clone()],
            });
            lenses.push(EditorCodeLens {
                line: c.header_line,
                title: "Accept Incoming Change".to_string(),
                command: Some("merge-conflict.accept.incoming".to_string()),
                arguments: vec![cid.clone()],
            });
            lenses.push(EditorCodeLens {
                line: c.header_line,
                title: "Accept Both Changes".to_string(),
                command: Some("merge-conflict.accept.both".to_string()),
                arguments: vec![cid.clone()],
            });
            lenses.push(EditorCodeLens {
                line: c.header_line,
                title: "Compare Changes".to_string(),
                command: Some("merge-conflict.compare".to_string()),
                arguments: vec![cid],
            });
        }
        self.merge_conflicts = conflicts;
        self.merge_code_lenses = lenses;
    }

    fn effective_code_lenses(&self) -> Vec<EditorCodeLens> {
        if self.merge_code_lenses.is_empty() {
            self.code_lenses.clone()
        } else if self.code_lenses.is_empty() {
            self.merge_code_lenses.clone()
        } else {
            let mut combined = Vec::with_capacity(self.code_lenses.len() + self.merge_code_lenses.len());
            combined.extend(self.code_lenses.iter().cloned());
            combined.extend(self.merge_code_lenses.iter().cloned());
            combined
        }
    }

    pub fn set_document_links(&mut self, links: Vec<EditorDocumentLink>) {
        self.document_links = links;
    }

    pub fn set_signature_help(
        &mut self,
        sig_help: Option<(Vec<SignatureEntry>, usize, usize)>,
        pos: Position,
    ) {
        if let Some((signatures, active_sig, active_param)) = sig_help {
            self.signature_help
                .show(signatures, active_sig, active_param, pos);
        } else {
            self.signature_help.hide();
        }
    }

    pub fn clear_signature_help(&mut self) {
        self.signature_help.hide();
    }

    /// Close the suggestion list, parameter hints and hover of this view, as VS Code does when
    /// the view loses focus, its tab changes or an undo/redo runs.
    pub fn dismiss_popups(&mut self) {
        if self.autocomplete.is_visible {
            self.autocomplete.hide();
        }
        self.signature_help.hide();
        if self.lsp_hover.is_some() {
            self.clear_lsp_hover();
        }
    }

    pub fn open_peek_view(
        &mut self,
        kind: PeekKind,
        title: impl Into<String>,
        anchor_line: usize,
        items: Vec<PeekLocationItem>,
    ) {
        self.peek_view.open(kind, title, anchor_line, items);
    }

    pub fn close_peek_view(&mut self) {
        self.peek_view.close();
    }

    pub fn word_at_position(&self, pos: Position) -> String {
        let (ws, we) = self.word_range_at(pos);
        if ws.line != pos.line || we.line != pos.line || we.column <= ws.column {
            return String::new();
        }
        let buf = self.buffer.read();
        let Some(line) = buf.get_line_content(pos.line) else {
            return String::new();
        };
        let b_start = utf16_col_to_byte_offset(&line, ws.column);
        let b_end = utf16_col_to_byte_offset(&line, we.column).min(line.len());
        if b_start < b_end && line.is_char_boundary(b_start) && line.is_char_boundary(b_end) {
            line[b_start..b_end].to_string()
        } else {
            String::new()
        }
    }

    pub fn start_rename(&mut self, position: Position, current_name: impl Into<String>) {
        let initial = current_name.into();
        let seed = if initial.is_empty() {
            self.word_at_position(position)
        } else {
            initial
        };
        self.rename_input.open(position, seed);
    }

    pub fn hover_request_position(&self) -> Option<Position> {
        self.hover_request_position
    }

    pub fn take_last_action(&mut self) -> Option<EditorAction> {
        self.last_action.take()
    }

    pub fn merge_lsp_completions(
        &mut self,
        lsp_items: Vec<CompletionItem>,
        trigger_pos: Position,
        trigger_char: Option<char>,
    ) {
        if lsp_items.is_empty() {
            return;
        }
        if self.autocomplete.is_visible {
            let mut merged = lsp_items;
            for existing in &self.autocomplete.all_items {
                if !merged.iter().any(|i| i.label == existing.label) {
                    merged.push(existing.clone());
                }
            }
            let current_filter = self.autocomplete.filter_query.clone();
            self.autocomplete.all_items = merged;
            self.autocomplete.update_filter(&current_filter);
        } else if trigger_char.is_none() {
            // Quick suggestions / Ctrl+Space: anchor at the word being typed and filter by it.
            let (word_start, prefix) = self.completion_word_before_cursor();
            self.autocomplete.show(lsp_items, word_start, None);
            if !prefix.is_empty() {
                self.autocomplete.update_filter(&prefix);
            }
        } else {
            self.autocomplete.show(lsp_items, trigger_pos, trigger_char);
        }
        self.sync_autocomplete_anchor_prefix();
    }

    /// Hand the suggest widget the text before its anchor, for items that replace more than the
    /// typed word (a whole Emmet abbreviation such as `ul>li*3`).
    fn sync_autocomplete_anchor_prefix(&mut self) {
        let anchor = self.autocomplete.trigger_position;
        let prefix = self
            .buffer
            .read()
            .get_line_content(anchor.line)
            .map(|line| {
                let end = utf16_col_to_byte_offset(&line, anchor.column).min(line.len());
                line[..end].to_string()
            })
            .unwrap_or_default();
        self.autocomplete.set_anchor_line_prefix(prefix);
    }

    pub fn apply_format_edits(&mut self, edits: &[RangeEdit]) -> bool {
        self.apply_text_edits(edits)
    }

    pub fn visual_column_at(&self, pos: Position) -> usize {
        let buf = self.buffer.read();
        let line_content = buf.get_line_content(pos.line).unwrap_or_default();
        utf16_col_to_display_col(&line_content, pos.column)
    }

    pub fn caret_x_offset(&self, pos: Position, font: &FontMetrics) -> f32 {
        let buf = self.buffer.read();
        let line_content = buf.get_line_content(pos.line).unwrap_or_default();
        bounded_utf16_col_x(font, &line_content, pos.column, self.tab_size)
    }

    fn sync_highlighter_on_edit(&self, min_affected_line: Option<usize>) {
        self.bump_buffer_layout_epoch();
        let mut guard = self.syntax_highlighter.lock();
        if let Some(sh) = guard.as_mut() {
            #[cfg(feature = "desktop")]
            if sh.has_tree_sitter() {
                if self.is_large_file() {
                    *self.ts_text_cache.lock() = None;
                    sh.invalidate_all();
                    return;
                }
                let mut cache_guard = self.ts_text_cache.lock();
                let scratch = cache_guard.get_or_insert_with(String::new);
                scratch.clear();
                {
                    let buf = self.buffer.read();
                    buf.copy_range_into(0, buf.len(), scratch);
                }
                sh.sync_tree_sitter_text(scratch);
                return;
            }
            if let Some(line) = min_affected_line {
                sh.invalidate_from(line);
            } else {
                sh.invalidate_all();
            }
        }
    }

    /// Incrementally update `tree-sitter` via `apply_tree_sitter_edit` using an in-place
    /// cached text mirror, eliminating per-keystroke `PieceTable::to_string()` copies and
    /// O(N) prefix/suffix scans.
    #[cfg(feature = "desktop")]
    fn sync_tree_sitter_with_buf(
        &self,
        sh: &mut SyntaxHighlighter,
        applied_edits: &[(usize, usize, String)],
        buf: &PieceTable,
    ) {
        if buf.len() >= self.large_file_byte_threshold
            || buf.line_count() >= self.large_file_line_threshold
        {
            *self.ts_text_cache.lock() = None;
            sh.invalidate_all();
            return;
        }
        let expected_len = buf.len();
        let mut cache_guard = self.ts_text_cache.lock();
        if let Some(cached) = cache_guard.as_mut() {
            let mut valid = true;
            for (start, del_len, ins) in applied_edits {
                let end = start.saturating_add(*del_len);
                if end <= cached.len()
                    && cached.is_char_boundary(*start)
                    && cached.is_char_boundary(end)
                {
                    cached.replace_range(*start..end, ins);
                    sh.apply_tree_sitter_edit(*start, *del_len, ins, cached);
                } else {
                    valid = false;
                    break;
                }
            }
            if valid && cached.len() == expected_len {
                return;
            }
        }
        // Fallback if cache was uninitialized or buffer was mutated externally.
        let scratch = cache_guard.get_or_insert_with(String::new);
        scratch.clear();
        buf.copy_range_into(0, buf.len(), scratch);
        sh.sync_tree_sitter_text(scratch);
    }

    fn sync_highlighter_on_byte_edits(
        &self,
        applied_edits: &[(usize, usize, String)],
        min_affected_line: Option<usize>,
    ) {
        self.bump_buffer_layout_epoch();
        let mut guard = self.syntax_highlighter.lock();
        let Some(sh) = guard.as_mut() else {
            return;
        };

        #[cfg(feature = "desktop")]
        if sh.has_tree_sitter() {
            let buf = self.buffer.read();
            self.sync_tree_sitter_with_buf(sh, applied_edits, &buf);
            return;
        }

        let _ = applied_edits;
        if let Some(line) = min_affected_line {
            sh.invalidate_from(line);
        } else {
            sh.invalidate_all();
        }
    }

    fn sync_highlighter_on_byte_edits_with_range(
        &self,
        applied_edits: &[(usize, usize, String)],
        start_line: usize,
        old_end_excl: usize,
        new_end_excl: usize,
        buf: &PieceTable,
    ) {
        self.bump_buffer_layout_epoch();
        let mut guard = self.syntax_highlighter.lock();
        let Some(sh) = guard.as_mut() else {
            return;
        };

        #[cfg(feature = "desktop")]
        if sh.has_tree_sitter() {
            self.sync_tree_sitter_with_buf(sh, applied_edits, buf);
            return;
        }

        let _ = applied_edits;
        sh.invalidate_line_edit_incremental(
            start_line,
            old_end_excl,
            new_end_excl,
            self.max_tokenization_line_length,
            |line_idx, out| buf.copy_line_content_into(line_idx, out),
        );
    }

    /// Unsaved changes. A read-only document (the hex view of a binary file) never has any
    /// (hand-test note N9).
    pub fn is_dirty(&self) -> bool {
        self.document.as_ref().is_some_and(|d| {
            let d = d.read();
            d.is_dirty && !d.is_read_only && !d.is_binary
        })
    }

    /// Apply configured save-time whitespace / newline hygiene hooks before saving.
    pub fn apply_save_formatting(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        let mut changed = false;
        if self.trim_trailing_whitespace_on_save {
            changed |= self.trim_trailing_whitespace();
        }
        if self.trim_final_newlines_on_save {
            changed |= self.trim_final_newlines();
        }
        if self.insert_final_newline_on_save {
            changed |= self.insert_final_newline();
        }
        changed
    }

    pub fn save_sync(&mut self, fs: &FileSystemService) -> Result<FileMetadata, FileSystemError> {
        if self.is_read_only
            || self.is_binary_viewer()
            || self.document.as_ref().is_some_and(|d| {
                let r = d.read();
                r.is_read_only || r.is_binary
            })
        {
            return Err(crate::document::read_only_save_error());
        }
        self.apply_save_formatting();
        if let Some(doc) = &self.document {
            let meta = doc.write().save_sync(fs)?;
            self.undo_stack.mark_saved();
            Ok(meta)
        } else {
            Err(FileSystemError::NotFound(std::path::PathBuf::from("unnamed")))
        }
    }

    pub async fn save_async(&mut self, fs: &FileSystemService) -> Result<FileMetadata, FileSystemError> {
        if self.is_read_only
            || self.is_binary_viewer()
            || self.document.as_ref().is_some_and(|d| {
                let r = d.read();
                r.is_read_only || r.is_binary
            })
        {
            return Err(crate::document::read_only_save_error());
        }
        self.apply_save_formatting();
        let (path, content, encoding) = if let Some(doc) = &self.document {
            let d = doc.read();
            let p = d.path.clone().ok_or_else(|| {
                FileSystemError::NotFound(std::path::PathBuf::from("unnamed"))
            })?;
            (p, d.text(), d.encoding)
        } else {
            return Err(FileSystemError::NotFound(std::path::PathBuf::from("unnamed")));
        };

        let meta = if encoding == TextEncoding::Utf8 {
            fs.write_atomic(&path, &content).await?
        } else {
            let bytes = encoding
                .try_encode(&content)
                .map_err(|e| e.into_save_error(&path))?;
            crate::document::write_atomic_bytes_async(fs, &path, &bytes, &content).await?
        };
        if let Some(doc) = &self.document {
            doc.write().mark_saved(meta.clone());
        }
        self.undo_stack.mark_saved();
        Ok(meta)
    }



    #[allow(clippy::should_implement_trait)]
    pub fn from_str(content: &str) -> Self {
        let mut view = Self::new(Arc::new(RwLock::new(PieceTable::from_str(content))));
        view.eol = EndOfLine::detect(content);
        view
    }

    /// Construct an `EditorView` directly around an existing shared `TextDocument`.
    pub fn from_document(doc: Arc<RwLock<TextDocument>>) -> Self {
        let buffer = doc.read().buffer.clone();
        Self::new(buffer).with_document(doc)
    }

    /// Construct an `EditorView` backed by `doc` while deferring initial folding computation
    /// until the caller invokes [`Self::set_language`].
    pub fn from_document_without_folding(doc: Arc<RwLock<TextDocument>>) -> Self {
        let buffer = doc.read().buffer.clone();
        Self::new_without_folding(buffer).with_document(doc)
    }

    pub fn primary_position(&self) -> Position {
        self.cursor_state.primary().active
    }

    pub fn set_primary_position(&mut self, pos: Position) {
        self.cursor_state.set_primary(pos);
    }

    pub fn text(&self) -> String {
        self.buffer.read().to_string()
    }

    pub fn gutter_width(&self, font: &FontMetrics) -> f32 {
        if self.line_numbers == LineNumbersMode::Off {
            return 28.0;
        }
        let line_count = self.buffer.read().line_count();
        let digits = line_count.to_string().len();
        let char_w = if font.char_width.is_finite() && font.char_width > 0.0 {
            font.char_width
        } else {
            0.0
        };
        let raw = (digits + 4) as f32 * char_w + 14.0;
        if raw.is_finite() {
            raw.max(56.0)
        } else {
            56.0
        }
    }

    /// Returns a canonical TextMate scope context string (`"string"`, `"comment"`, `"regex"`,
    /// or `""`) for the cursor position `(line_idx, byte_col)` using active line syntax tokens
    /// (with a lightweight local quote/comment fallback if no highlighter is attached).
    fn active_token_scope_at(&self, line_idx: usize, byte_col: usize) -> String {
        let line = self
            .buffer
            .read()
            .get_line_content(line_idx)
            .unwrap_or_default();
        if line.len() <= self.max_tokenization_line_length {
            let mut guard = self.syntax_highlighter.lock();
            if let Some(sh) = guard.as_mut() {
                let tokens = sh.get_line_tokens(line_idx, &line);
                let is_comment = |scope: crate::syntax::SyntaxScope| {
                    matches!(
                        scope,
                        crate::syntax::SyntaxScope::Comment
                            | crate::syntax::SyntaxScope::CommentLine
                            | crate::syntax::SyntaxScope::CommentBlock
                            | crate::syntax::SyntaxScope::CommentDoc
                    )
                };
                let is_string = |scope: crate::syntax::SyntaxScope| {
                    matches!(
                        scope,
                        crate::syntax::SyntaxScope::String
                            | crate::syntax::SyntaxScope::StringQuoted
                            | crate::syntax::SyntaxScope::StringTemplate
                    )
                };
                // Strictly inside a token (e.g., between opening/closing string quotes or inside a comment)
                if let Some(tok) = tokens.iter().find(|t| byte_col > t.start && byte_col < t.end) {
                    if is_string(tok.scope) {
                        return "string".to_string();
                    }
                    if is_comment(tok.scope) {
                        return "comment".to_string();
                    }
                    return String::new();
                }
                // At the end of a comment token (e.g., EOL of `// comment|` or `/* ... |`): still inside comment!
                if byte_col > 0 {
                    let prev_probe = byte_col.saturating_sub(1);
                    if let Some(tok) = tokens
                        .iter()
                        .find(|t| prev_probe >= t.start && prev_probe < t.end)
                    {
                        if is_comment(tok.scope) {
                            return "comment".to_string();
                        }
                    }
                }
                if let Some(tok) = tokens.iter().find(|t| byte_col >= t.start && byte_col < t.end) {
                    if is_comment(tok.scope) {
                        return "comment".to_string();
                    }
                    return String::new();
                }
            }
        }
        // Lightweight fallback when syntax highlighter has not been attached yet
        let prefix = if byte_col <= line.len() && line.is_char_boundary(byte_col) {
            &line[..byte_col]
        } else {
            &line
        };
        let mut in_double = false;
        let mut in_single = false;
        let mut escaped = false;
        let line_comment = self
            .language_config
            .as_ref()
            .and_then(|c| c.comments.line_comment.as_deref());
        let bytes = prefix.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if !in_double && !in_single {
                if let Some(lc) = line_comment {
                    if !lc.is_empty() && bytes[i..].starts_with(lc.as_bytes()) {
                        return "comment".to_string();
                    }
                }
                if bytes[i..].starts_with(b"/*") {
                    return "comment".to_string();
                }
            }
            let b = bytes[i];
            if escaped {
                escaped = false;
            } else if b == b'\\' && (in_double || in_single) {
                escaped = true;
            } else if b == b'"' && !in_single {
                in_double = !in_double;
            } else if b == b'\'' && !in_double {
                in_single = !in_single;
            }
            i += 1;
        }
        if in_double || in_single {
            "string".to_string()
        } else {
            String::new()
        }
    }

    /// Trigger autocomplete when `autocomplete.quick_suggestions` allows quick suggestions
    /// at the current cursor position (respecting live comment/string token scopes).
    pub fn maybe_trigger_quick_suggest(&mut self) -> bool {
        if self.quick_suggest_allowed_at_cursor() {
            self.trigger_suggest(None);
            self.autocomplete.is_visible
        } else {
            false
        }
    }

    /// Whether `editor.quickSuggestions` wants suggestions for the word before the cursor (not in
    /// a comment or string unless configured, and the word is long enough).
    pub fn quick_suggest_allowed_at_cursor(&self) -> bool {
        if self.is_read_only || self.is_large_file() {
            return false;
        }
        let pos = self.primary_position();
        let line = self
            .buffer
            .read()
            .get_line_content(pos.line)
            .unwrap_or_default();
        let byte_col = utf16_col_to_byte_offset(&line, pos.column);
        let scope = self.active_token_scope_at(pos.line, byte_col);
        let in_comment = scope == "comment";
        let in_string = scope == "string";
        crate::completion::should_trigger_quick_suggest(
            &line,
            pos.column,
            in_comment,
            in_string,
            &self.autocomplete.quick_suggestions,
        )
    }

    /// The word being typed before the cursor and where it starts, as the suggest widget filters
    /// it (CSS words include `-`, as in `font-family`).
    pub fn completion_word_before_cursor(&self) -> (Position, String) {
        let pos = self.primary_position();
        let lang = self.detected_language_id().unwrap_or_default();
        let line = self.buffer.read().get_line_content(pos.line).unwrap_or_default();
        let col_byte = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
        let start_byte = line[..col_byte]
            .char_indices()
            .rev()
            .take_while(|(_, ch)| is_completion_word_char(&lang, *ch))
            .last()
            .map_or(col_byte, |(idx, _)| idx);
        (
            Position::new(pos.line, byte_offset_to_utf16_col(&line, start_byte)),
            line[start_byte..col_byte].to_string(),
        )
    }

    pub fn trigger_suggest(&mut self, trigger_char: Option<char>) {
        let pos = self.primary_position();
        let lang = self
            .detected_language_id()
            .unwrap_or_else(|| "rust".to_string());

        // Calculate UTF-16-safe trigger anchor position and prefix
        let (trigger_pos, prefix) = {
            let buf = self.buffer.read();
            if let Some(line) = buf.get_line_content(pos.line) {
                let col_byte = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
                if trigger_char.is_none() {
                    let mut word_start_byte = col_byte;
                    while word_start_byte > 0 {
                        let prev_idx = line[..word_start_byte]
                            .char_indices()
                            .last()
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        let ch = line[prev_idx..word_start_byte].chars().next().unwrap();
                        if is_completion_word_char(&lang, ch) {
                            word_start_byte = prev_idx;
                        } else {
                            break;
                        }
                    }
                    let prefix = if col_byte > word_start_byte {
                        line[word_start_byte..col_byte].to_string()
                    } else {
                        String::new()
                    };
                    let word_start_u16 = byte_offset_to_utf16_col(&line, word_start_byte);
                    (Position::new(pos.line, word_start_u16), prefix)
                } else {
                    (pos, String::new())
                }
            } else {
                (pos, String::new())
            }
        };

        let mut items = Vec::new();

        // 1. Query external completion provider if attached
        if let Some(provider) = &self.completion_provider {
            let prov_items = (provider)(&lang, pos, trigger_char);
            items.extend(prov_items);
        }

        // 2. Registered built-in, user, and extension snippets from `SnippetRegistry`
        if trigger_char.is_none() {
            for snip_item in self
                .snippet_registry
                .completion_items_for_language(&lang, &prefix)
            {
                if !items
                    .iter()
                    .any(|i| i.label == snip_item.label && i.kind == snip_item.kind)
                {
                    items.push(snip_item);
                }
            }
        }

        // 3. Built-in keywords, snippets, and document identifiers (bounded window on large files)
        let scan_text = {
            let buf = self.buffer.read();
            if buf.len() >= self.large_file_byte_threshold
                || buf.line_count() >= self.large_file_line_threshold
            {
                let start_l = pos.line.saturating_sub(64);
                let end_l = pos.line.saturating_add(64).min(buf.line_count());
                let mut local = String::new();
                for l in start_l..end_l {
                    if let Some(line_s) = buf.get_line_content(l) {
                        local.push_str(&line_s);
                        local.push('\n');
                    }
                }
                local
            } else {
                buf.to_string()
            }
        };
        let current_pref = if prefix.is_empty() {
            None
        } else {
            Some(prefix.as_str())
        };
        let builtin = get_builtin_completions(&lang, trigger_char, &scan_text, current_pref);
        for b in builtin {
            if !items.iter().any(|i| i.label == b.label) {
                items.push(b);
            }
        }

        if !items.is_empty() {
            self.autocomplete.show(items, trigger_pos, trigger_char);
            if !prefix.is_empty() {
                self.autocomplete.update_filter(&prefix);
            }
            self.sync_autocomplete_anchor_prefix();
        }
    }

    pub fn commit_autocomplete(&mut self) -> bool {
        self.commit_autocomplete_internal(None)
    }

    /// Commit the selected completion item and append a triggering `commitCharacter`
    /// (such as `.`, `(`, `;`), applying any `additionalTextEdits`.
    pub fn commit_autocomplete_with_char(&mut self, ch: char) -> bool {
        self.commit_autocomplete_internal(Some(ch))
    }

    fn commit_autocomplete_internal(&mut self, commit_char: Option<char>) -> bool {
        if self.is_read_only || !self.autocomplete.is_visible {
            return false;
        }

        let primary_before = self.primary_position();
        let pre_sels = self.cursor_state.selections.clone();
        let prev_past_len = self.undo_stack.past_len();
        let snippet_ctx = self.build_snippet_context();
        let use_crlf = self.end_of_line() == EndOfLine::Crlf;
        let old_line_count;
        let committed;
        {
            let mut buf = self.buffer.write();
            old_line_count = buf.line_count();
            committed = self.autocomplete.commit_with_snippet_context(
                &mut buf,
                &mut self.cursor_state,
                &mut self.undo_stack,
                commit_char,
                Some(&snippet_ctx),
                use_crlf,
            );
        }

        if let Some((item, live_session)) = committed {
            if live_session.is_some() {
                self.snippet_session = live_session;
            }
            if let Some(command) = item.command {
                self.last_action = Some(EditorAction::ExecuteCommand(command));
            }
            let post_sels = self.cursor_state.selections.clone();
            let lang = self.detected_language_id();
            let (fold_shifts, max_line) = {
                let buf = self.buffer.read();
                commands::clamp_anchor_offset(&mut self.selection_anchor_offset, &buf);
                let new_line_count = buf.line_count();
                let delta = new_line_count as isize - old_line_count as isize;
                self.folding_model
                    .adjust_for_edit(primary_before.line, delta, &buf, lang.as_deref());
                let max_l = primary_before
                    .line
                    .saturating_add(delta.max(0) as usize);
                if delta != 0 {
                    (vec![(primary_before.line, delta)], max_l)
                } else {
                    (Vec::new(), max_l)
                }
            };
            self.bump_folding_layout_epoch();
            self.record_cursor_undo_snapshot(prev_past_len, pre_sels, post_sels, fold_shifts);
            self.sync_highlighter_on_edit(Some(primary_before.line));
            self.refresh_merge_conflicts_for_edit(primary_before.line, max_line);
            self.sync_document_dirty_state();
            true
        } else {
            false
        }
    }

    // --- Editing & Movement Operations ---

    /// Applies per-selection edits atomically across all cursors:
    /// computes shifted post-edit byte offsets in ascending order, mutates `PieceTable`
    /// in descending order inside an `UndoRedoStack` group (when > 1 mutation), then
    /// converts final offsets to UTF-16 `Position`s and normalizes/merges cursors.
    fn apply_cursor_edits(&mut self, entries: Vec<(usize, usize, usize, String, bool)>) -> bool {
        self.apply_cursor_edits_with_typing_kind(entries, None)
    }

    fn apply_cursor_edits_with_typing_kind(
        &mut self,
        entries: Vec<(usize, usize, usize, String, bool)>,
        typing_kind: Option<TypingEditKind>,
    ) -> bool {
        if self.is_read_only {
            return false;
        }
        let num_sels = self.cursor_state.selections.len();
        if num_sels == 0 || entries.is_empty() {
            return false;
        }

        let pre_sels = self.cursor_state.selections.clone();
        let prev_past_len = self.undo_stack.past_len();

        let mut sorted = entries;
        sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)).then_with(|| a.0.cmp(&b.0)));

        // Align offsets against UTF-8 and CRLF boundaries before computing cumulative shifts.
        {
            let buf = self.buffer.read();
            for entry in &mut sorted {
                let s = buf.align_crlf_start(entry.1);
                let e = if entry.2 > entry.1 {
                    buf.align_crlf_end(entry.2).max(s)
                } else {
                    s
                };
                entry.1 = s;
                entry.2 = e;
            }
        }

        // Compute post-edit byte offsets in ascending order using cumulative byte shift.
        let mut shift: isize = 0;
        let mut final_offsets = vec![0usize; num_sels];
        let mut mutations: Vec<(usize, usize, String)> = Vec::new();
        let mut prev_mut: Option<(usize, usize)> = None;

        for (sel_idx, start_off, end_off, new_text, is_mut) in sorted {
            let overlaps_prev_mut = prev_mut.is_some_and(|(ps, pe)| {
                start_off < pe || (ps == pe && start_off == ps && end_off == pe)
            });
            if is_mut && !overlaps_prev_mut {
                let inserted_len = new_text.len() as isize;
                let deleted_len = end_off.saturating_sub(start_off) as isize;
                let new_off = (start_off as isize + shift + inserted_len).max(0) as usize;
                final_offsets[sel_idx] = new_off;
                shift += inserted_len - deleted_len;
                prev_mut = Some((start_off, end_off));
                mutations.push((start_off, end_off, new_text));
            } else {
                final_offsets[sel_idx] = (start_off as isize + shift).max(0) as usize;
            }
        }

        if mutations.is_empty() {
            return false;
        }

        // Linked editing hook: mirror single-cursor edits inside a linked range to sibling ranges.
        let linked_applied = if self.linked_editing_enabled
            && !self.linked_editing_ranges.is_empty()
            && mutations.len() == 1
        {
            self.expand_linked_editing_mutations(&mut mutations, &mut final_offsets)
        } else {
            false
        };

        let min_start_offset = mutations.iter().map(|m| m.0).min().unwrap_or(0);
        let max_end_offset = mutations.iter().map(|m| m.1).max().unwrap_or(0);
        let min_affected_line;
        let old_max_affected_line;
        let old_line_count;
        let mut max_affected_line;
        let mut fold_shifts: Vec<(usize, isize)> = Vec::new();
        let mut applied_byte_edits: Vec<(usize, usize, String)> =
            Vec::with_capacity(mutations.len());

        {
            let mut buf = self.buffer.write();
            old_line_count = buf.line_count();
            min_affected_line = buf.offset_to_position(min_start_offset).0;
            old_max_affected_line = buf.offset_to_position(max_end_offset.min(buf.len())).0;
            max_affected_line = old_max_affected_line;

            let use_group = mutations.len() > 1;
            let use_typing_coalesce = !use_group && !linked_applied && typing_kind.is_some();
            if use_group {
                self.undo_stack.begin_group();
            }

            for (start_off, end_off, new_text) in mutations.into_iter().rev() {
                let edit_start_line = buf.offset_to_position(start_off.min(buf.len())).0;
                let del_len = end_off.saturating_sub(start_off);
                let (actual_start, deleted) = if del_len > 0 {
                    buf.delete_aligned(start_off, del_len)
                } else {
                    (buf.align_crlf_start(start_off), String::new())
                };
                let actual_start = if !new_text.is_empty() {
                    buf.insert_aligned(actual_start, &new_text)
                } else {
                    actual_start
                };
                let deleted_lines = deleted.bytes().filter(|&b| b == b'\n').count() as isize;
                let inserted_lines = new_text.bytes().filter(|&b| b == b'\n').count() as isize;
                let mut_lines_delta = inserted_lines - deleted_lines;
                if mut_lines_delta != 0 {
                    fold_shifts.push((edit_start_line, mut_lines_delta));
                    if mut_lines_delta > 0 {
                        max_affected_line =
                            max_affected_line.saturating_add(mut_lines_delta as usize);
                    }
                }
                applied_byte_edits.push((actual_start, deleted.len(), new_text.clone()));
                let text_edit = if !deleted.is_empty() && !new_text.is_empty() {
                    Some(TextEdit::replace(actual_start, &deleted, &new_text))
                } else if !deleted.is_empty() {
                    Some(TextEdit::delete(actual_start, &deleted))
                } else if !new_text.is_empty() {
                    Some(TextEdit::insert(actual_start, &new_text))
                } else {
                    None
                };
                if let Some(te) = text_edit {
                    if use_typing_coalesce {
                        if let Some(kind) = typing_kind {
                            self.undo_stack.push_typing_edit(te, kind);
                        } else {
                            self.undo_stack.push_edit(te);
                        }
                    } else {
                        self.undo_stack.push_edit(te);
                    }
                }
            }

            if use_group {
                self.undo_stack.end_group();
            }

            let buf_len = buf.len();
            let mut updated_sels = Vec::with_capacity(num_sels);
            for off in final_offsets {
                let (line, col) = buf.offset_to_position(off.min(buf_len));
                updated_sels.push(Selection::cursor(Position::new(line, col)));
            }
            self.cursor_state.selections = updated_sels;
        }

        self.cursor_state.normalize_and_merge();
        let post_sels = self.cursor_state.selections.clone();
        self.record_cursor_undo_snapshot(prev_past_len, pre_sels, post_sels, fold_shifts.clone());

        let lang = self.detected_language_id();
        let had_fold_shifts = !fold_shifts.is_empty();
        let collapsed_fp_before = self.folding_model.collapsed_fingerprint();
        {
            let buf = self.buffer.read();
            for (edit_line, delta) in fold_shifts {
                self.folding_model.shift_lines_for_edit(edit_line, delta);
            }
            if !self.is_large_file() {
                self.folding_model.recompute(&buf, lang.as_deref());
            }
        }
        let cursor_lines: Vec<usize> = self
            .cursor_state
            .selections
            .iter()
            .map(|s| s.active.line)
            .collect();
        let mut any_unfolded = false;
        for l in cursor_lines {
            if self.folding_model.unfold_containing(l) {
                any_unfolded = true;
            }
        }
        if any_unfolded
            || (had_fold_shifts && self.folding_model.has_collapsed())
            || self.folding_model.collapsed_fingerprint() != collapsed_fp_before
        {
            self.bump_folding_layout_epoch();
        }

        {
            let buf = self.buffer.read();
            commands::adjust_anchor_offset_for_byte_edits(
                &mut self.selection_anchor_offset,
                &applied_byte_edits,
                &buf,
            );
            let new_line_count = buf.line_count();
            let old_end_excl = old_max_affected_line.saturating_add(1).min(old_line_count);
            let new_end_excl = (old_end_excl as isize
                + (new_line_count as isize - old_line_count as isize))
                .clamp(min_affected_line as isize, new_line_count as isize)
                as usize;
            self.sync_highlighter_on_byte_edits_with_range(
                &applied_byte_edits,
                min_affected_line,
                old_end_excl,
                new_end_excl,
                &buf,
            );
            self.update_visual_layout_for_line_range(
                &buf,
                min_affected_line,
                old_end_excl,
                new_end_excl,
            );
        }
        self.refresh_merge_conflicts_for_edit(min_affected_line, max_affected_line);
        self.sync_document_dirty_state();

        // Keep live SnippetSession mirrors synchronized across typing, backspace, delete, paste, and insert_text.
        if !self.in_snippet_mirror_sync && self.snippet_session.is_some() {
            if applied_byte_edits.len() == 1 && self.cursor_state.selections.len() == 1 {
                let (actual_start, deleted_len, ref inserted) = applied_byte_edits[0];
                self.sync_snippet_session_for_edit(
                    actual_start,
                    actual_start.saturating_add(deleted_len),
                    inserted,
                );
            } else {
                self.snippet_session = None;
            }
        }
        true
    }

    /// Mirror a single-cursor edit inside one of `self.linked_editing_ranges` into all
    /// sibling linked ranges, updating `self.linked_editing_ranges` and `final_offsets`.
    fn expand_linked_editing_mutations(
        &mut self,
        mutations: &mut Vec<(usize, usize, String)>,
        final_offsets: &mut [usize],
    ) -> bool {
        let Some((edit_start, edit_end, new_text)) = mutations.first().cloned() else {
            return false;
        };
        let buf = self.buffer.read();
        let mut range_offsets: Vec<(usize, usize)> = self
            .linked_editing_ranges
            .iter()
            .map(|r| {
                let s = buf.position_to_offset(r.start.line, r.start.column);
                let e = buf.position_to_offset(r.end.line, r.end.column);
                if s <= e { (s, e) } else { (e, s) }
            })
            .collect();
        drop(buf);

        let Some(active_idx) = range_offsets
            .iter()
            .position(|&(rs, re)| edit_start >= rs && edit_end <= re)
        else {
            return false;
        };
        if range_offsets.len() < 2 {
            return false;
        }
        let (active_rs, _) = range_offsets[active_idx];
        let rel_start = edit_start - active_rs;
        let del_len = edit_end - edit_start;

        let mut expanded: Vec<(usize, usize, String)> = Vec::with_capacity(range_offsets.len());
        let mut shift_before_primary: isize = 0;
        let delta = new_text.len() as isize - del_len as isize;

        for (idx, &(rs, re)) in range_offsets.iter().enumerate() {
            if idx == active_idx {
                expanded.push((edit_start, edit_end, new_text.clone()));
            } else {
                let m_start = (rs + rel_start).min(re);
                let m_end = (m_start + del_len).min(re);
                if m_start < edit_start {
                    shift_before_primary += new_text.len() as isize - (m_end - m_start) as isize;
                }
                expanded.push((m_start, m_end, new_text.clone()));
            }
        }
        expanded.sort_by_key(|m| m.0);

        // Update tracked linked ranges for subsequent edits.
        let mut running_shift: isize = 0;
        let mut indexed: Vec<(usize, usize, usize)> = range_offsets
            .iter()
            .enumerate()
            .map(|(i, &(rs, re))| (i, rs, re))
            .collect();
        indexed.sort_by_key(|t| t.1);
        for (i, rs, re) in indexed {
            let new_rs = (rs as isize + running_shift).max(0) as usize;
            let new_re = (re as isize + running_shift + delta).max(new_rs as isize) as usize;
            range_offsets[i] = (new_rs, new_re);
            running_shift += delta;
        }

        // Convert updated byte ranges back after mutations will apply (stored temporarily as byte offsets
        // via approximation; exact position recomputation runs right below once mutations apply).
        // For single-line tag edits (the primary linked-editing use case), col delta equals UTF-16 delta.
        let utf16_delta = new_text.chars().map(char::len_utf16).sum::<usize>() as isize
            - self
                .buffer
                .read()
                .get_range(edit_start, edit_end)
                .chars()
                .map(char::len_utf16)
                .sum::<usize>() as isize;
        let mut new_ranges = self.linked_editing_ranges.clone();
        // Sort indices in document order to adjust same-line sibling offsets accurately
        let mut order: Vec<usize> = (0..new_ranges.len()).collect();
        order.sort_by_key(|&i| new_ranges[i].start);
        let mut line_col_shifts: HashMap<usize, isize> = HashMap::new();
        for i in order {
            let r = &mut new_ranges[i];
            let s_shift = *line_col_shifts.get(&r.start.line).unwrap_or(&0);
            r.start.column = (r.start.column as isize + s_shift).max(0) as usize;
            if r.end.line == r.start.line {
                r.end.column = (r.end.column as isize + s_shift + utf16_delta)
                    .max(r.start.column as isize) as usize;
                *line_col_shifts.entry(r.start.line).or_insert(0) += utf16_delta;
            } else {
                r.end.column = (r.end.column as isize + utf16_delta).max(0) as usize;
            }
        }
        self.linked_editing_ranges = new_ranges;

        if let Some(first_off) = final_offsets.first_mut() {
            *first_off = (*first_off as isize + shift_before_primary).max(0) as usize;
        }
        *mutations = expanded;
        true
    }

    pub fn delete_selection(&mut self) -> bool {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.cursor_state.normalize_and_merge();
        let has_non_empty = self.cursor_state.selections.iter().any(|s| !s.is_empty());
        if !has_non_empty {
            return false;
        }

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let s = sel.start();
                    let e = sel.end();
                    let s_off = buf.position_to_offset(s.line, s.column);
                    let e_off = buf.position_to_offset(e.line, e.column);
                    let (so, eo) = if s_off <= e_off {
                        (s_off, e_off)
                    } else {
                        (e_off, s_off)
                    };
                    (idx, so, eo, String::new(), eo > so)
                })
                .collect()
        };

        if !self.apply_cursor_edits(entries) {
            for sel in &mut self.cursor_state.selections {
                let s = sel.start();
                *sel = Selection::cursor(s);
            }
            self.cursor_state.normalize_and_merge();
            false
        } else {
            true
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.cursor_state.normalize_and_merge();

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let s = sel.start();
                    let e = sel.end();
                    let s_off = buf.position_to_offset(s.line, s.column);
                    let e_off = buf.position_to_offset(e.line, e.column);
                    let (so, eo) = if s_off <= e_off {
                        (s_off, e_off)
                    } else {
                        (e_off, s_off)
                    };
                    (idx, so, eo, text.to_string(), true)
                })
                .collect()
        };

        self.apply_cursor_edits(entries);
    }

    pub fn delete_backwards(&mut self) {
        if self.is_read_only {
            return;
        }
        self.preferred_visual_col = None;
        if self.delete_selection() {
            return;
        }
        self.cursor_state.normalize_and_merge();

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            let buf_len = buf.len();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let off = buf.position_to_offset(sel.active.line, sel.active.column);
                    // Empty-pair bracket/quote deletion: `(|)` -> deletes both opener & closer
                    if self.auto_closing_brackets && off > 0 && off < buf_len {
                        let prev_b = buf.get_byte(off - 1);
                        let next_b = buf.get_byte(off);
                        let is_empty_pair = matches!(
                            (prev_b, next_b),
                            (Some(b'('), Some(b')'))
                                | (Some(b'['), Some(b']'))
                                | (Some(b'{'), Some(b'}'))
                                | (Some(b'"'), Some(b'"'))
                                | (Some(b'\''), Some(b'\''))
                        );
                        if is_empty_pair {
                            return (idx, off - 1, off + 1, String::new(), true);
                        }
                    }
                    if off > 0 {
                        let prev = buf.prev_grapheme_boundary(off);
                        (idx, prev, off, String::new(), true)
                    } else {
                        (idx, 0, 0, String::new(), false)
                    }
                })
                .collect()
        };

        self.auto_closed_offsets.clear();
        self.apply_cursor_edits_with_typing_kind(entries, Some(TypingEditKind::Backspace));
    }

    pub fn delete_forwards(&mut self) {
        if self.is_read_only {
            return;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        if self.delete_selection() {
            return;
        }
        self.cursor_state.normalize_and_merge();

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            let buf_len = buf.len();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let off = buf.position_to_offset(sel.active.line, sel.active.column);
                    if off < buf_len {
                        let next = buf.next_grapheme_boundary(off);
                        (idx, off, next, String::new(), true)
                    } else {
                        (idx, off, off, String::new(), false)
                    }
                })
                .collect()
        };

        self.apply_cursor_edits_with_typing_kind(entries, Some(TypingEditKind::DeleteForward));
    }

    pub fn move_cursor_left(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        {
            let buf = self.buffer.read();
            for sel in &mut self.cursor_state.selections {
                // Arrow selection collapse: Left without Shift collapses a non-empty selection to its start.
                if !select && !sel.is_empty() {
                    let start = sel.start();
                    *sel = Selection::cursor(start);
                    continue;
                }
                let pos = sel.active;
                let offset = buf.position_to_offset(pos.line, pos.column);
                let target = if offset > 0 {
                    let prev_offset = buf.prev_grapheme_boundary(offset);
                    let (new_line, new_col) = buf.offset_to_position(prev_offset);
                    Position::new(new_line, new_col)
                } else {
                    pos
                };
                if select {
                    sel.active = target;
                } else {
                    *sel = Selection::cursor(target);
                }
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    pub fn move_cursor_right(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        {
            let buf = self.buffer.read();
            let buf_len = buf.len();
            for sel in &mut self.cursor_state.selections {
                // Arrow selection collapse: Right without Shift collapses a non-empty selection to its end.
                if !select && !sel.is_empty() {
                    let end = sel.end();
                    *sel = Selection::cursor(end);
                    continue;
                }
                let pos = sel.active;
                let offset = buf.position_to_offset(pos.line, pos.column);
                let target = if offset < buf_len {
                    let next_offset = buf.next_grapheme_boundary(offset);
                    let (new_line, new_col) = buf.offset_to_position(next_offset);
                    Position::new(new_line, new_col)
                } else {
                    pos
                };
                if select {
                    sel.active = target;
                } else {
                    *sel = Selection::cursor(target);
                }
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    pub fn move_cursor_up(&mut self, select: bool) {
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let wrap_cols = self.current_wrap_columns();
        {
            let buf = self.buffer.read();
            let primary_sel = self.cursor_state.primary();
            let primary_pos = if !select && !primary_sel.is_empty() {
                primary_sel.start()
            } else {
                primary_sel.active
            };
            if wrap_cols.is_some() {
                let (next_desired, next_sels) =
                    self.with_visual_layout(&buf, wrap_cols, |visual| {
                        let (_, p_vcol) =
                            visual.buffer_pos_to_visual(primary_pos, &buf, &self.folding_model);
                        let desired = self.preferred_visual_col.unwrap_or(p_vcol);
                        let updated: Vec<Selection> = self
                            .cursor_state
                            .selections
                            .iter()
                            .enumerate()
                            .map(|(idx, sel)| {
                                let pos = if !select && !sel.is_empty() {
                                    sel.start()
                                } else {
                                    sel.active
                                };
                                let (cur_vrow, cur_vcol) =
                                    visual.buffer_pos_to_visual(pos, &buf, &self.folding_model);
                                if cur_vrow > 0 {
                                    let target_vcol = if idx == 0 { desired } else { cur_vcol };
                                    let target =
                                        visual.visual_to_buffer_pos(cur_vrow - 1, target_vcol, &buf);
                                    if select {
                                        Selection::new(sel.anchor, target)
                                    } else {
                                        Selection::cursor(target)
                                    }
                                } else if !select {
                                    Selection::cursor(pos)
                                } else {
                                    sel.clone()
                                }
                            })
                            .collect();
                        (Some(desired), updated)
                    });
                self.preferred_visual_col = next_desired;
                self.cursor_state.selections = next_sels;
            } else {
                let desired_vis_col = *self.preferred_visual_col.get_or_insert_with(|| {
                    let line = buf.get_line_content(primary_pos.line).unwrap_or_default();
                    utf16_col_to_display_col(&line, primary_pos.column)
                });
                for (idx, sel) in self.cursor_state.selections.iter_mut().enumerate() {
                    let pos = if !select && !sel.is_empty() {
                        sel.start()
                    } else {
                        sel.active
                    };
                    if let Some(target_line) = self.folding_model.prev_visible_line(pos.line) {
                        let cur_line = buf.get_line_content(pos.line).unwrap_or_default();
                        let vis_col = if idx == 0 {
                            desired_vis_col
                        } else {
                            utf16_col_to_display_col(&cur_line, pos.column)
                        };
                        let content = buf.get_line_content(target_line).unwrap_or_default();
                        let target_col = display_col_to_utf16_col(&content, vis_col);
                        let target = Position::new(target_line, target_col);
                        if select {
                            sel.active = target;
                        } else {
                            *sel = Selection::cursor(target);
                        }
                    } else if !select {
                        *sel = Selection::cursor(pos);
                    }
                }
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    pub fn move_cursor_down(&mut self, select: bool) {
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let wrap_cols = self.current_wrap_columns();
        {
            let buf = self.buffer.read();
            let line_count = buf.line_count();
            let primary_sel = self.cursor_state.primary();
            let primary_pos = if !select && !primary_sel.is_empty() {
                primary_sel.end()
            } else {
                primary_sel.active
            };
            if wrap_cols.is_some() {
                let (next_desired, next_sels) =
                    self.with_visual_layout(&buf, wrap_cols, |visual| {
                        let total_rows = visual.total_rows();
                        let (_, p_vcol) =
                            visual.buffer_pos_to_visual(primary_pos, &buf, &self.folding_model);
                        let desired = self.preferred_visual_col.unwrap_or(p_vcol);
                        let updated: Vec<Selection> = self
                            .cursor_state
                            .selections
                            .iter()
                            .enumerate()
                            .map(|(idx, sel)| {
                                let pos = if !select && !sel.is_empty() {
                                    sel.end()
                                } else {
                                    sel.active
                                };
                                let (cur_vrow, cur_vcol) =
                                    visual.buffer_pos_to_visual(pos, &buf, &self.folding_model);
                                if cur_vrow + 1 < total_rows {
                                    let target_vcol = if idx == 0 { desired } else { cur_vcol };
                                    let target =
                                        visual.visual_to_buffer_pos(cur_vrow + 1, target_vcol, &buf);
                                    if select {
                                        Selection::new(sel.anchor, target)
                                    } else {
                                        Selection::cursor(target)
                                    }
                                } else if !select {
                                    Selection::cursor(pos)
                                } else {
                                    sel.clone()
                                }
                            })
                            .collect();
                        (Some(desired), updated)
                    });
                self.preferred_visual_col = next_desired;
                self.cursor_state.selections = next_sels;
            } else {
                let desired_vis_col = *self.preferred_visual_col.get_or_insert_with(|| {
                    let line = buf.get_line_content(primary_pos.line).unwrap_or_default();
                    utf16_col_to_display_col(&line, primary_pos.column)
                });
                for (idx, sel) in self.cursor_state.selections.iter_mut().enumerate() {
                    let pos = if !select && !sel.is_empty() {
                        sel.end()
                    } else {
                        sel.active
                    };
                    if let Some(target_line) = self.folding_model.next_visible_line(pos.line, line_count) {
                        let cur_line = buf.get_line_content(pos.line).unwrap_or_default();
                        let vis_col = if idx == 0 {
                            desired_vis_col
                        } else {
                            utf16_col_to_display_col(&cur_line, pos.column)
                        };
                        let content = buf.get_line_content(target_line).unwrap_or_default();
                        let target_col = display_col_to_utf16_col(&content, vis_col);
                        let target = Position::new(target_line, target_col);
                        if select {
                            sel.active = target;
                        } else {
                            *sel = Selection::cursor(target);
                        }
                    } else if !select {
                        *sel = Selection::cursor(pos);
                    }
                }
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    /// Smart `Home`: when word wrap is active on a continuation row, jumps to the visual row
    /// start first (and to logical first-non-whitespace / column 0 on second press); otherwise
    /// toggles between the first non-whitespace column on the line and column 0.
    pub fn move_cursor_home(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let wrap_cols = self.current_wrap_columns();
        {
            let buf = self.buffer.read();
            let updated: Vec<Selection> = self
                .cursor_state
                .selections
                .iter()
                .map(|sel| {
                    let line = buf.get_line_content(sel.active.line).unwrap_or_default();
                    let first_non_ws_col = line
                        .char_indices()
                        .find(|(_, c)| !c.is_whitespace())
                        .map_or(0, |(b_idx, _)| byte_offset_to_utf16_col(&line, b_idx));
                    let target_col = if wrap_cols.is_some() {
                        let maybe_seg = self.with_visual_layout(&buf, wrap_cols, |visual| {
                            visual.segment_for_buffer_pos(sel.active, &buf, &self.folding_model)
                        });
                        if let Some(seg) = maybe_seg.filter(|s| !s.is_first_segment) {
                            if sel.active.column != seg.utf16_start {
                                seg.utf16_start
                            } else if first_non_ws_col < seg.utf16_start {
                                first_non_ws_col
                            } else {
                                0
                            }
                        } else if sel.active.column == first_non_ws_col {
                            0
                        } else {
                            first_non_ws_col
                        }
                    } else if sel.active.column == first_non_ws_col {
                        0
                    } else {
                        first_non_ws_col
                    };
                    let target = Position::new(sel.active.line, target_col);
                    if select {
                        Selection::new(sel.anchor, target)
                    } else {
                        Selection::cursor(target)
                    }
                })
                .collect();
            self.cursor_state.selections = updated;
        }
        self.cursor_state.normalize_and_merge();
    }

    /// Smart `End`: when word wrap is active on a non-final visual row, jumps to the visual row
    /// end first (and to logical line end on second press); otherwise jumps to logical line end.
    pub fn move_cursor_end(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let wrap_cols = self.current_wrap_columns();
        {
            let buf = self.buffer.read();
            let updated: Vec<Selection> = self
                .cursor_state
                .selections
                .iter()
                .map(|sel| {
                    let line = buf.get_line_content(sel.active.line).unwrap_or_default();
                    let line_len: usize = line.chars().map(char::len_utf16).sum();
                    let target_col = if wrap_cols.is_some() {
                        let maybe_seg = self.with_visual_layout(&buf, wrap_cols, |visual| {
                            visual.segment_for_buffer_pos(sel.active, &buf, &self.folding_model)
                        });
                        if let Some(seg) = maybe_seg.filter(|s| !s.is_last_segment) {
                            let seg_slice = line.get(seg.byte_start..seg.byte_end).unwrap_or_default();
                            let last_u16 = seg_slice.chars().next_back().map_or(0, char::len_utf16);
                            let vis_row_end = seg.utf16_end.saturating_sub(last_u16).max(seg.utf16_start);
                            if sel.active.column != vis_row_end {
                                vis_row_end
                            } else {
                                line_len
                            }
                        } else {
                            line_len
                        }
                    } else {
                        line_len
                    };
                    let target = Position::new(sel.active.line, target_col);
                    if select {
                        Selection::new(sel.anchor, target)
                    } else {
                        Selection::cursor(target)
                    }
                })
                .collect();
            self.cursor_state.selections = updated;
        }
        self.cursor_state.normalize_and_merge();
    }

    // --- Multi-Cursor & Folding Commands ---

    pub fn insert_cursor_above(&mut self) -> bool {
        let before = self.cursor_state.selections.len();
        let mut additions = Vec::new();
        {
            let buf = self.buffer.read();
            for sel in &self.cursor_state.selections {
                let pos = sel.active;
                if let Some(target_line) = self.folding_model.prev_visible_line(pos.line) {
                    let content = buf.get_line_content(target_line).unwrap_or_default();
                    let target_col = clamp_utf16_col(&content, pos.column);
                    additions.push(Selection::cursor(Position::new(target_line, target_col)));
                }
            }
        }
        for sel in additions {
            self.cursor_state.add_selection(sel);
        }
        self.cursor_state.normalize_and_merge();
        self.cursor_state.selections.len() > before
    }

    pub fn insert_cursor_below(&mut self) -> bool {
        let before = self.cursor_state.selections.len();
        let mut additions = Vec::new();
        {
            let buf = self.buffer.read();
            let line_count = buf.line_count();
            for sel in &self.cursor_state.selections {
                let pos = sel.active;
                if let Some(target_line) = self.folding_model.next_visible_line(pos.line, line_count)
                {
                    let content = buf.get_line_content(target_line).unwrap_or_default();
                    let target_col = clamp_utf16_col(&content, pos.column);
                    additions.push(Selection::cursor(Position::new(target_line, target_col)));
                }
            }
        }
        for sel in additions {
            self.cursor_state.add_selection(sel);
        }
        self.cursor_state.normalize_and_merge();
        self.cursor_state.selections.len() > before
    }

    pub fn add_selection_to_next_find_match(&mut self) -> bool {
        // Case 1: Single empty cursor -> select word under cursor (UTF-16 column safe)
        if self.cursor_state.selections.len() == 1 && self.cursor_state.primary().is_empty() {
            let pos = self.primary_position();
            let buf = self.buffer.read();
            let Some(line_content) = buf.get_line_content(pos.line) else {
                return false;
            };
            let byte_col = utf16_col_to_byte_offset(&line_content, pos.column);
            let is_word = |c: char| self.classify_word_char(c) == 2;

            let on_word = line_content[byte_col..]
                .chars()
                .next()
                .is_some_and(is_word);
            let before_word = byte_col > 0
                && line_content[..byte_col]
                    .chars()
                    .next_back()
                    .is_some_and(is_word);

            if !on_word && !before_word {
                return false;
            }

            let mut word_start = byte_col;
            while word_start > 0 {
                if let Some((prev_idx, ch)) = line_content[..word_start].char_indices().next_back()
                {
                    if is_word(ch) {
                        word_start = prev_idx;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            let mut word_end = byte_col;
            while word_end < line_content.len() {
                if let Some(ch) = line_content[word_end..].chars().next() {
                    if is_word(ch) {
                        word_end += ch.len_utf8();
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            if word_end <= word_start {
                return false;
            }

            let start_col = crate::model::byte_offset_to_utf16_col(&line_content, word_start);
            let end_col = crate::model::byte_offset_to_utf16_col(&line_content, word_end);
            *self.cursor_state.primary_mut() = Selection::new(
                Position::new(pos.line, start_col),
                Position::new(pos.line, end_col),
            );
            return true;
        }

        // Case 2: Find next occurrence of primary selection starting after the newest selection
        let primary = self.cursor_state.primary().clone();
        if primary.is_empty() {
            return false;
        }

        let buf = self.buffer.read();
        let p_s = primary.start();
        let p_e = primary.end();
        let p_start_off = buf.position_to_offset(p_s.line, p_s.column);
        let p_end_off = buf.position_to_offset(p_e.line, p_e.column);
        let needle = buf.get_range(p_start_off, p_end_off);
        if needle.is_empty() {
            return false;
        }

        let existing_ranges: Vec<(usize, usize)> = self
            .cursor_state
            .selections
            .iter()
            .map(|sel| {
                let s = sel.start();
                let e = sel.end();
                let so = buf.position_to_offset(s.line, s.column);
                let eo = buf.position_to_offset(e.line, e.column);
                if so <= eo { (so, eo) } else { (eo, so) }
            })
            .collect();

        let search_from = existing_ranges
            .last()
            .map_or(p_end_off, |&(_, eo)| eo);
        let total_len = buf.len();

        let find_non_overlapping = |start_at: usize, limit_end: usize| -> Option<(usize, usize)> {
            let mut cursor = buf.floor_char_boundary(start_at.min(total_len));
            let limit = limit_end.min(total_len);
            while cursor < limit {
                let m_start = buf.find_in_range(cursor, limit, &needle)?;
                let m_end = m_start + needle.len();
                let overlaps = existing_ranges
                    .iter()
                    .any(|&(es, ee)| m_start < ee && es < m_end);
                if !overlaps {
                    return Some((m_start, m_end));
                }
                cursor = buf.next_char_boundary(m_start).max(m_start + 1);
            }
            None
        };

        let found = find_non_overlapping(search_from, total_len)
            .or_else(|| find_non_overlapping(0, search_from));

        if let Some((m_start, m_end)) = found {
            let (s_line, s_col) = buf.offset_to_position(m_start);
            let (e_line, e_col) = buf.offset_to_position(m_end);
            drop(buf);
            self.cursor_state.add_selection(Selection::new(
                Position::new(s_line, s_col),
                Position::new(e_line, e_col),
            ));
            let u1 = self.folding_model.unfold_containing(s_line);
            let u2 = self.folding_model.unfold_containing(e_line);
            if u1 || u2 {
                self.bump_folding_layout_epoch();
            }
            self.cursor_state.normalize_and_merge();
            true
        } else {
            false
        }
    }

    fn clamp_cursors_to_visible(&mut self) {
        let buf = self.buffer.read();
        for sel in &mut self.cursor_state.selections {
            let mut changed = false;
            if self.folding_model.is_line_hidden(sel.active.line) {
                if let Some(header) = self.folding_model.enclosing_collapsed_start(sel.active.line) {
                    let header_content = buf.get_line_content(header).unwrap_or_default();
                    let clamped_col = clamp_utf16_col(&header_content, sel.active.column);
                    sel.active = Position::new(header, clamped_col);
                    changed = true;
                }
            }
            if self.folding_model.is_line_hidden(sel.anchor.line) {
                if let Some(header) = self.folding_model.enclosing_collapsed_start(sel.anchor.line) {
                    let header_content = buf.get_line_content(header).unwrap_or_default();
                    let clamped_col = clamp_utf16_col(&header_content, sel.anchor.column);
                    sel.anchor = Position::new(header, clamped_col);
                    changed = true;
                }
            }
            if changed && sel.is_empty() {
                sel.anchor = sel.active;
            }
        }
        drop(buf);
        self.cursor_state.normalize_and_merge();
    }

    pub fn fold_at_cursor(&mut self) -> bool {
        let line = self.primary_position().line;
        let target = if self.folding_model.is_foldable(line) && !self.folding_model.is_collapsed(line) {
            Some(line)
        } else {
            self.folding_model.find_enclosing_fold(line)
        };
        if let Some(start) = target {
            if self.folding_model.fold(start) {
                self.bump_folding_layout_epoch();
                self.clamp_cursors_to_visible();
                self.clamp_scroll_top();
                return true;
            }
        }
        false
    }

    pub fn unfold_at_cursor(&mut self) -> bool {
        let line = self.primary_position().line;
        if self.folding_model.is_collapsed(line) {
            if self.folding_model.unfold(line) {
                self.bump_folding_layout_epoch();
                return true;
            }
            return false;
        }
        if let Some(start) = self.folding_model.find_enclosing_collapsed_fold(line) {
            if self.folding_model.unfold(start) {
                self.bump_folding_layout_epoch();
                return true;
            }
        }
        false
    }

    pub fn fold_all(&mut self) {
        self.folding_model.fold_all();
        self.bump_folding_layout_epoch();
        self.clamp_cursors_to_visible();
        self.clamp_scroll_top();
    }

    pub fn unfold_all(&mut self) {
        self.folding_model.unfold_all();
        self.bump_folding_layout_epoch();
    }

    /// Supply LSP `textDocument/foldingRange` ranges onto this editor's `FoldingModel`.
    pub fn set_lsp_folding_ranges(&mut self, ranges: Vec<LspFoldingRange>) {
        let line_count = self.buffer.read().line_count();
        self.folding_model.set_lsp_ranges(ranges, line_count);
        self.bump_folding_layout_epoch();
        self.clamp_cursors_to_visible();
        self.clamp_scroll_top();
    }

    /// Clear LSP folding ranges and fall back to local syntax/indentation folding.
    pub fn clear_lsp_folding_ranges(&mut self) {
        self.folding_model.clear_lsp_ranges();
        let lang = self.detected_language_id();
        {
            let buf = self.buffer.read();
            if !self.is_large_file() {
                self.folding_model.recompute(&buf, lang.as_deref());
            }
        }
        self.bump_folding_layout_epoch();
        self.clamp_scroll_top();
    }

    /// Fold all ranges at nesting level `level` (`1..=7`, VS Code `Fold Level N`).
    pub fn fold_level(&mut self, level: usize) -> usize {
        let count = self.folding_model.fold_level(level);
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    /// Unfold all ranges at nesting level `level` (`1..=7`).
    pub fn unfold_level(&mut self, level: usize) -> usize {
        let count = self.folding_model.unfold_level(level);
        if count > 0 {
            self.bump_folding_layout_epoch();
        }
        count
    }

    pub fn fold_all_comments(&mut self) -> usize {
        let count = self.folding_model.fold_all_comments();
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    pub fn fold_all_regions(&mut self) -> usize {
        let count = self.folding_model.fold_all_regions();
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    pub fn unfold_all_regions(&mut self) -> usize {
        let count = self.folding_model.unfold_all_regions();
        if count > 0 {
            self.bump_folding_layout_epoch();
        }
        count
    }

    pub fn fold_all_imports(&mut self) -> usize {
        let count = self.folding_model.fold_all_imports();
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    pub fn fold_recursively_at_cursor(&mut self) -> usize {
        let line = self.primary_position().line;
        let target = if self.folding_model.is_foldable(line) {
            Some(line)
        } else {
            self.folding_model.find_enclosing_fold(line)
        };
        let count = target.map_or(0, |start| self.folding_model.fold_recursively(start));
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    pub fn unfold_recursively_at_cursor(&mut self) -> usize {
        let line = self.primary_position().line;
        let target = if self.folding_model.is_foldable(line) {
            Some(line)
        } else {
            self.folding_model.find_enclosing_collapsed_fold(line)
        };
        let count = target.map_or(0, |start| self.folding_model.unfold_recursively(start));
        if count > 0 {
            self.bump_folding_layout_epoch();
        }
        count
    }

    fn selection_line_ranges(&self) -> Vec<(usize, usize)> {
        self.cursor_state
            .selections
            .iter()
            .map(|sel| {
                let start = sel.start();
                let end = sel.end();
                let end_line = if end.line > start.line && end.column == 0 {
                    end.line - 1
                } else {
                    end.line
                };
                (start.line, end_line)
            })
            .collect()
    }

    /// `editor.toggleFoldRecursively`: toggle collapse state of the region(s) at/enclosing
    /// each cursor and all nested descendants. Returns the number of regions changed.
    pub fn toggle_fold_recursively_at_cursor(&mut self) -> usize {
        let lines: Vec<usize> = self
            .cursor_state
            .selections
            .iter()
            .map(|s| s.active.line)
            .collect();
        let count = self.folding_model.toggle_fold_recursively_at_lines(&lines);
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    /// `editor.foldAllExcept`: fold every foldable region in the document except regions
    /// enclosing or intersecting the current cursor(s)/selection(s) and their ancestors.
    /// Returns the number of newly collapsed regions.
    pub fn fold_all_except(&mut self) -> usize {
        let ranges = self.selection_line_ranges();
        let count = self.folding_model.fold_all_except(&ranges);
        if count > 0 {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
        }
        count
    }

    /// `editor.unfoldAllExcept`: unfold every collapsed region in the document except regions
    /// enclosing or intersecting the current cursor(s)/selection(s) (and nested folds hidden
    /// inside an excluded collapsed region). Returns the number of unfolded regions.
    pub fn unfold_all_except(&mut self) -> usize {
        let ranges = self.selection_line_ranges();
        let count = self.folding_model.unfold_all_except(&ranges);
        if count > 0 {
            self.bump_folding_layout_epoch();
        }
        count
    }

    /// Create and collapse a manual folding range spanning the current primary selection.
    pub fn create_manual_fold_from_selection(&mut self) -> bool {
        let (start_line, end_line) = self.selected_line_range();
        let line_count = self.buffer.read().line_count();
        let clamped_end = end_line.min(line_count.saturating_sub(1));
        if self.folding_model.create_manual_fold(start_line, clamped_end) {
            self.bump_folding_layout_epoch();
            self.clamp_cursors_to_visible();
            self.clamp_scroll_top();
            true
        } else {
            false
        }
    }

    /// Remove any manual folding range intersecting the primary cursor line.
    pub fn remove_manual_fold_at_cursor(&mut self) -> bool {
        let line = self.primary_position().line;
        let target_start = self
            .folding_model
            .manual_ranges()
            .iter()
            .find(|r| line >= r.start_line && line <= r.end_line)
            .map(|r| r.start_line)
            .unwrap_or(line);
        let removed = self.folding_model.remove_manual_fold(target_start);
        if removed {
            let lang = self.detected_language_id();
            let buf = self.buffer.read();
            if !self.is_large_file() {
                self.folding_model.recompute(&buf, lang.as_deref());
            }
            self.bump_folding_layout_epoch();
        }
        removed
    }

    pub fn save_fold_state(&self) -> FoldingPersistenceState {
        self.folding_model.save_state()
    }

    pub fn restore_fold_state(&mut self, state: &FoldingPersistenceState) {
        let line_count = self.buffer.read().line_count();
        self.folding_model.restore_state(state, line_count);
        self.bump_folding_layout_epoch();
        self.clamp_cursors_to_visible();
        self.clamp_scroll_top();
    }

    pub fn fold_state_json(&self) -> Result<String, String> {
        self.folding_model
            .to_persistent_json()
            .map_err(|e| e.to_string())
    }

    pub fn restore_fold_state_json(&mut self, json: &str) -> Result<(), String> {
        let line_count = self.buffer.read().line_count();
        self.folding_model
            .restore_from_persistent_json(json, line_count)
            .map_err(|e| e.to_string())?;
        self.bump_folding_layout_epoch();
        self.clamp_cursors_to_visible();
        self.clamp_scroll_top();
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.dismiss_popups();
        let past_before = self.undo_stack.past_len();
        let mut buf = self.buffer.write();
        if let Some((target_offset, fallback_shifts)) = self.undo_stack.undo_with_line_deltas(&mut buf) {
            let snapshot = if self.cursor_undo_snapshots.len() == past_before {
                self.cursor_undo_snapshots.pop().flatten()
            } else if self.cursor_undo_snapshots.len() > past_before {
                self.cursor_undo_snapshots.truncate(self.undo_stack.past_len());
                None
            } else {
                None
            };

            let restored_eol = if let Some(snap) = snapshot {
                let pre_eol = snap.pre_eol;
                let mut restored: Vec<Selection> = snap
                    .pre_sels
                    .iter()
                    .map(|sel| clamp_selection_to_buffer(&buf, sel))
                    .collect();
                if restored.is_empty() {
                    let (line, col) = buf.offset_to_position(target_offset);
                    restored.push(Selection::cursor(Position::new(line, col)));
                }
                self.cursor_state.selections = restored;
                self.cursor_state.normalize_and_merge();

                for &(line, delta) in snap.fold_shifts.iter().rev() {
                    self.folding_model.shift_lines_for_edit(line, -delta);
                }

                let future_len = self.undo_stack.future_len();
                if future_len > 0 {
                    let target_base = future_len - 1;
                    if self.cursor_redo_snapshots.len() > target_base {
                        self.cursor_redo_snapshots.truncate(target_base);
                    }
                    while self.cursor_redo_snapshots.len() < target_base {
                        self.cursor_redo_snapshots.push(None);
                    }
                    self.cursor_redo_snapshots.push(Some(snap));
                }
                pre_eol
            } else {
                let (line, col) = buf.offset_to_position(target_offset);
                self.cursor_state.clear_secondary_cursors();
                self.cursor_state.set_primary(Position::new(line, col));

                for (edit_line, delta) in fallback_shifts {
                    self.folding_model.shift_lines_for_edit(edit_line, delta);
                }

                let future_len = self.undo_stack.future_len();
                if future_len > 0 {
                    let target_base = future_len - 1;
                    if self.cursor_redo_snapshots.len() > target_base {
                        self.cursor_redo_snapshots.truncate(target_base);
                    }
                    while self.cursor_redo_snapshots.len() < target_base {
                        self.cursor_redo_snapshots.push(None);
                    }
                    self.cursor_redo_snapshots.push(None);
                }
                let (crlf_n, lf_n) = buf.detect_eol_counts();
                if crlf_n > 0 || lf_n > 0 {
                    Some(if crlf_n > lf_n {
                        EndOfLine::Crlf
                    } else {
                        EndOfLine::Lf
                    })
                } else {
                    None
                }
            };

            let is_large = buf.len() >= self.large_file_byte_threshold
                || buf.line_count() >= self.large_file_line_threshold;
            if !is_large {
                let lang = self.detected_language_id();
                self.folding_model.recompute(&buf, lang.as_deref());
            }
            commands::clamp_anchor_offset(&mut self.selection_anchor_offset, &buf);
            drop(buf);

            if let Some(eol) = restored_eol {
                self.eol = eol;
                if let Some(doc) = &self.document {
                    doc.write().eol = eol;
                }
            }

            let cursor_lines: Vec<usize> = self
                .cursor_state
                .selections
                .iter()
                .flat_map(|s| [s.anchor.line, s.active.line])
                .collect();
            for l in cursor_lines {
                self.folding_model.unfold_containing(l);
            }
            self.snippet_session = None;
            self.bump_folding_layout_epoch();
            self.sync_highlighter_on_edit(None);
            self.clamp_scroll_top();
            self.refresh_merge_conflicts();
            self.sync_document_dirty_state();
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.dismiss_popups();
        let future_before = self.undo_stack.future_len();
        let mut buf = self.buffer.write();
        if let Some((target_offset, fallback_shifts)) = self.undo_stack.redo_with_line_deltas(&mut buf) {
            let snapshot = if self.cursor_redo_snapshots.len() == future_before {
                self.cursor_redo_snapshots.pop().flatten()
            } else if self.cursor_redo_snapshots.len() > future_before {
                self.cursor_redo_snapshots.truncate(self.undo_stack.future_len());
                None
            } else {
                None
            };

            let restored_eol = if let Some(snap) = snapshot {
                let post_eol = snap.post_eol;
                let mut restored: Vec<Selection> = snap
                    .post_sels
                    .iter()
                    .map(|sel| clamp_selection_to_buffer(&buf, sel))
                    .collect();
                if restored.is_empty() {
                    let (line, col) = buf.offset_to_position(target_offset);
                    restored.push(Selection::cursor(Position::new(line, col)));
                }
                self.cursor_state.selections = restored;
                self.cursor_state.normalize_and_merge();

                for &(line, delta) in &snap.fold_shifts {
                    self.folding_model.shift_lines_for_edit(line, delta);
                }

                let past_len = self.undo_stack.past_len();
                if past_len > 0 {
                    let target_base = past_len - 1;
                    if self.cursor_undo_snapshots.len() > target_base {
                        self.cursor_undo_snapshots.truncate(target_base);
                    }
                    while self.cursor_undo_snapshots.len() < target_base {
                        self.cursor_undo_snapshots.push(None);
                    }
                    self.cursor_undo_snapshots.push(Some(snap));
                }
                post_eol
            } else {
                let (line, col) = buf.offset_to_position(target_offset);
                self.cursor_state.clear_secondary_cursors();
                self.cursor_state.set_primary(Position::new(line, col));

                for (edit_line, delta) in fallback_shifts {
                    self.folding_model.shift_lines_for_edit(edit_line, delta);
                }

                let past_len = self.undo_stack.past_len();
                if past_len > 0 {
                    let target_base = past_len - 1;
                    if self.cursor_undo_snapshots.len() > target_base {
                        self.cursor_undo_snapshots.truncate(target_base);
                    }
                    while self.cursor_undo_snapshots.len() < target_base {
                        self.cursor_undo_snapshots.push(None);
                    }
                    self.cursor_undo_snapshots.push(None);
                }
                let (crlf_n, lf_n) = buf.detect_eol_counts();
                if crlf_n > 0 || lf_n > 0 {
                    Some(if crlf_n > lf_n {
                        EndOfLine::Crlf
                    } else {
                        EndOfLine::Lf
                    })
                } else {
                    None
                }
            };

            let is_large = buf.len() >= self.large_file_byte_threshold
                || buf.line_count() >= self.large_file_line_threshold;
            if !is_large {
                let lang = self.detected_language_id();
                self.folding_model.recompute(&buf, lang.as_deref());
            }
            commands::clamp_anchor_offset(&mut self.selection_anchor_offset, &buf);
            drop(buf);

            if let Some(eol) = restored_eol {
                self.eol = eol;
                if let Some(doc) = &self.document {
                    doc.write().eol = eol;
                }
            }

            let cursor_lines: Vec<usize> = self
                .cursor_state
                .selections
                .iter()
                .flat_map(|s| [s.anchor.line, s.active.line])
                .collect();
            for l in cursor_lines {
                self.folding_model.unfold_containing(l);
            }
            self.snippet_session = None;
            self.bump_folding_layout_epoch();
            self.sync_highlighter_on_edit(None);
            self.clamp_scroll_top();
            self.refresh_merge_conflicts();
            self.sync_document_dirty_state();
            true
        } else {
            false
        }
    }

    pub fn apply_text_edits(&mut self, edits: &[RangeEdit]) -> bool {
        if self.is_read_only || edits.is_empty() {
            return false;
        }

        let pre_sels = self.cursor_state.selections.clone();
        let prev_past_len = self.undo_stack.past_len();

        let mut offset_edits = Vec::with_capacity(edits.len());
        {
            let buf = self.buffer.read();
            for edit in edits {
                let s = buf.position_to_offset(edit.range.start.line, edit.range.start.column);
                let e = buf.position_to_offset(edit.range.end.line, edit.range.end.column);
                let (start_offset, end_offset) = if s <= e { (s, e) } else { (e, s) };
                offset_edits.push((start_offset, end_offset, edit.new_text.clone()));
            }
        }

        // Sort descending by start offset, then descending by end offset
        offset_edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

        let mut fold_shifts: Vec<(usize, isize)> = Vec::new();
        let mut applied_byte_edits: Vec<(usize, usize, String)> =
            Vec::with_capacity(offset_edits.len());
        let mut min_affected_line = usize::MAX;
        let mut max_affected_line = 0usize;
        self.undo_stack.begin_group();
        {
            let mut buf = self.buffer.write();
            for (start_offset, end_offset, new_text) in offset_edits {
                let start = buf.align_crlf_start(start_offset.min(buf.len()));
                let end = if end_offset > start_offset {
                    buf.align_crlf_end(end_offset.min(buf.len())).max(start)
                } else {
                    start
                };
                let edit_start_line = buf.offset_to_position(start).0;
                min_affected_line = min_affected_line.min(edit_start_line);
                max_affected_line = max_affected_line.max(buf.offset_to_position(end).0);
                let del_len = end.saturating_sub(start);
                let (actual_start, deleted_text) = if del_len > 0 {
                    buf.delete_aligned(start, del_len)
                } else {
                    (start, String::new())
                };

                let actual_start = if !new_text.is_empty() {
                    buf.insert_aligned(actual_start, &new_text)
                } else {
                    actual_start
                };

                let del_lines = deleted_text.bytes().filter(|&b| b == b'\n').count() as isize;
                let ins_lines = new_text.bytes().filter(|&b| b == b'\n').count() as isize;
                let delta = ins_lines - del_lines;
                if delta != 0 {
                    fold_shifts.push((edit_start_line, delta));
                    if delta > 0 {
                        max_affected_line = max_affected_line.saturating_add(delta as usize);
                    }
                }

                applied_byte_edits.push((actual_start, deleted_text.len(), new_text.clone()));
                self.undo_stack.push_edit(TextEdit::replace(
                    actual_start,
                    &deleted_text,
                    &new_text,
                ));
            }
        }
        self.undo_stack.end_group();

        let (new_line, new_col) = {
            let buf = self.buffer.read();
            let primary = self.primary_position();
            let offset = buf.position_to_offset(primary.line, primary.column).min(buf.len());
            let pos = buf.offset_to_position(offset);
            let lang = self.detected_language_id();
            for &(edit_line, delta) in &fold_shifts {
                self.folding_model.shift_lines_for_edit(edit_line, delta);
            }
            if !self.is_large_file() {
                self.folding_model.recompute(&buf, lang.as_deref());
            }
            commands::adjust_anchor_offset_for_byte_edits(
                &mut self.selection_anchor_offset,
                &applied_byte_edits,
                &buf,
            );
            pos
        };
        self.cursor_state.clear_secondary_cursors();
        self.cursor_state.set_primary(Position::new(new_line, new_col));
        let post_sels = self.cursor_state.selections.clone();
        self.record_cursor_undo_snapshot(prev_past_len, pre_sels, post_sels, fold_shifts);
        self.folding_model.unfold_containing(new_line);
        self.bump_folding_layout_epoch();

        let min_line_opt = (min_affected_line != usize::MAX).then_some(min_affected_line);
        self.sync_highlighter_on_byte_edits(&applied_byte_edits, min_line_opt);
        self.refresh_merge_conflicts_for_edit(min_line_opt.unwrap_or(0), max_affected_line);
        self.sync_document_dirty_state();

        true
    }

    /// Returns `true` while a smooth-scroll animation is still settling toward its target.
    pub fn has_active_smooth_scroll(&self) -> bool {
        self.scroll_target.is_some()
    }

    /// Move one 60 Hz frame towards the smooth-scroll target. Returns `true` while still moving.
    pub fn advance_smooth_scroll(&mut self) -> bool {
        self.advance_smooth_scroll_dt(1.0 / 60.0)
    }

    /// Frame-rate-independent smooth-scroll step for elapsed duration `dt_secs`.
    /// Uses exponential decay so 60 Hz, 120 Hz, and 144 Hz displays feel identical and
    /// stops cleanly (`scroll_target = None`) once settled so idle wakeups drop to zero.
    pub fn advance_smooth_scroll_dt(&mut self, dt_secs: f32) -> bool {
        const SMOOTH_SCROLL_DECAY_RATE: f32 = 22.0;
        const SETTLE_THRESHOLD_LINES: f32 = 0.005;

        let Some(target) = self.scroll_target else {
            return false;
        };
        if !target.is_finite() {
            self.scroll_target = None;
            return false;
        }
        if !self.scroll_top.is_finite() {
            self.scroll_top = target;
            self.scroll_target = None;
            return false;
        }
        let remaining = target - self.scroll_top;
        if !remaining.is_finite() || remaining.abs() < SETTLE_THRESHOLD_LINES {
            self.scroll_top = target;
            self.scroll_target = None;
            return false;
        }
        let dt = if dt_secs.is_finite() && dt_secs > 0.0 {
            dt_secs.clamp(0.001, 0.05)
        } else {
            1.0 / 60.0
        };
        let alpha = 1.0 - (-SMOOTH_SCROLL_DECAY_RATE * dt).exp();
        self.scroll_top += remaining * alpha;
        if (target - self.scroll_top).abs() < SETTLE_THRESHOLD_LINES {
            self.scroll_top = target;
            self.scroll_target = None;
            return false;
        }
        true
    }

    pub fn ensure_line_visible(&mut self, line: usize) {
        self.scroll_target = None;
        let cached = self.last_render_bounds.lock().clone();
        let Some((bounds, font)) = cached else {
            return;
        };
        if !bounds.is_finite_positive() || !font.line_height.is_finite() || font.line_height <= 0.0 {
            return;
        }
        let gutter_w = self.gutter_width(&font);
        let max_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
        let buf = self.buffer.read();
        let pos = clamp_position_to_buffer(&buf, Position::new(line, 0));
        let (vis_row, _) = self.with_visual_layout(&buf, max_cols, |visual| {
            visual.buffer_pos_to_visual(pos, &buf, &self.folding_model)
        });
        let visible_rows = (bounds.height() / font.line_height).floor().max(1.0);
        let cur_top = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let row_f = vis_row as f32;
        if row_f < cur_top || row_f >= cur_top + visible_rows {
            self.scroll_top = (row_f - 2.0).max(0.0);
        }
        drop(buf);
        self.clamp_scroll_top();
    }

    pub fn jump_to_position_and_unfold(&mut self, pos: Position) {
        let clamped = {
            let buf = self.buffer.read();
            clamp_position_to_buffer(&buf, pos)
        };
        if self.folding_model.unfold_containing(clamped.line) {
            self.bump_folding_layout_epoch();
        }
        self.cursor_state.clear_secondary_cursors();
        self.cursor_state.set_primary(clamped);
        self.ensure_line_visible(clamped.line);
    }

    fn selected_single_line_text(&self) -> Option<String> {
        let primary = self.cursor_state.primary();
        if primary.is_empty() {
            return None;
        }
        let s = primary.start();
        let e = primary.end();
        let buf = self.buffer.read();
        let s_off = buf.position_to_offset(s.line, s.column);
        let e_off = buf.position_to_offset(e.line, e.column);
        if e_off <= s_off {
            return None;
        }
        let text = buf.get_range(s_off, e_off);
        if text.is_empty() || text.contains('\n') || text.contains('\r') {
            None
        } else {
            Some(text)
        }
    }

    fn primary_start_offset(&self) -> usize {
        let s = self.cursor_state.primary().start();
        self.buffer.read().position_to_offset(s.line, s.column)
    }

    pub fn open_find(&mut self) {
        self.autocomplete.hide();
        self.is_focused = true;
        let saved_selection = {
            let primary = self.cursor_state.primary();
            (!primary.is_empty()).then(|| Range::new(primary.start(), primary.end()))
        };
        let prefill = self.selected_single_line_text();
        let origin = self.primary_start_offset();
        self.find_replace.open_find(prefill, origin);
        if saved_selection.is_some() && !self.find_replace.find_in_selection {
            self.find_replace.selection_scope = saved_selection;
        }
        if !self.find_replace.query.is_empty() {
            self.recompute_find_matches(true);
        }
    }

    pub fn open_replace(&mut self) {
        self.autocomplete.hide();
        self.is_focused = true;
        let saved_selection = {
            let primary = self.cursor_state.primary();
            (!primary.is_empty()).then(|| Range::new(primary.start(), primary.end()))
        };
        let prefill = self.selected_single_line_text();
        let origin = self.primary_start_offset();
        self.find_replace.open_replace(prefill, origin);
        if saved_selection.is_some() && !self.find_replace.find_in_selection {
            self.find_replace.selection_scope = saved_selection;
        }
        if !self.find_replace.query.is_empty() {
            self.recompute_find_matches(true);
        }
    }

    pub fn close_find(&mut self) {
        self.find_replace.close();
        self.is_focused = true;
    }

    fn recompute_find_matches(&mut self, jump_to_current: bool) {
        {
            let buf = self.buffer.read();
            self.find_replace.compute_matches(&buf);
        }
        if jump_to_current {
            if let Some(idx) = self.find_replace.current_match {
                self.jump_to_find_match(idx);
            }
        }
    }

    fn jump_to_find_match(&mut self, idx: usize) {
        let Some(m) = self.find_replace.matches.get(idx).cloned() else {
            return;
        };
        let u1 = self.folding_model.unfold_containing(m.range.start.line);
        let u2 = self.folding_model.unfold_containing(m.range.end.line);
        if u1 || u2 {
            self.bump_folding_layout_epoch();
        }
        self.cursor_state.clear_secondary_cursors();
        *self.cursor_state.primary_mut() = Selection::new(m.range.start, m.range.end);
        self.ensure_line_visible(m.range.start.line);
    }

    pub fn find_next(&mut self) -> bool {
        if let Some(idx) = self.find_replace.next_match() {
            self.jump_to_find_match(idx);
            true
        } else {
            false
        }
    }

    pub fn find_prev(&mut self) -> bool {
        if let Some(idx) = self.find_replace.prev_match() {
            self.jump_to_find_match(idx);
            true
        } else {
            false
        }
    }

    fn apply_offset_edits(&mut self, mut offset_edits: Vec<(usize, usize, String)>) -> bool {
        if self.is_read_only || offset_edits.is_empty() {
            return false;
        }
        let pre_sels = self.cursor_state.selections.clone();
        let prev_past_len = self.undo_stack.past_len();

        offset_edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

        let mut fold_shifts: Vec<(usize, isize)> = Vec::new();
        let mut applied_byte_edits: Vec<(usize, usize, String)> =
            Vec::with_capacity(offset_edits.len());
        let mut min_affected_line = usize::MAX;
        let mut max_affected_line = 0usize;
        let mut any_changed = false;
        self.undo_stack.begin_group();
        {
            let mut buf = self.buffer.write();
            for (start_offset, end_offset, new_text) in offset_edits {
                let start = buf.align_crlf_start(start_offset.min(buf.len()));
                let end = if end_offset > start_offset {
                    buf.align_crlf_end(end_offset.min(buf.len())).max(start)
                } else {
                    start
                };
                let del_len = end.saturating_sub(start);
                if del_len == 0 && new_text.is_empty() {
                    continue;
                }
                any_changed = true;
                let edit_start_line = buf.offset_to_position(start).0;
                min_affected_line = min_affected_line.min(edit_start_line);
                max_affected_line = max_affected_line.max(buf.offset_to_position(end).0);
                let (actual_start, deleted_text) = if del_len > 0 {
                    buf.delete_aligned(start, del_len)
                } else {
                    (start, String::new())
                };
                let actual_start = if !new_text.is_empty() {
                    buf.insert_aligned(actual_start, &new_text)
                } else {
                    actual_start
                };
                let del_lines = deleted_text.bytes().filter(|&b| b == b'\n').count() as isize;
                let ins_lines = new_text.bytes().filter(|&b| b == b'\n').count() as isize;
                let delta = ins_lines - del_lines;
                if delta != 0 {
                    fold_shifts.push((edit_start_line, delta));
                    if delta > 0 {
                        max_affected_line = max_affected_line.saturating_add(delta as usize);
                    }
                }
                applied_byte_edits.push((actual_start, deleted_text.len(), new_text.clone()));
                self.undo_stack.push_edit(TextEdit::replace(
                    actual_start,
                    &deleted_text,
                    &new_text,
                ));
            }
        }
        self.undo_stack.end_group();
        if !any_changed {
            return false;
        }

        let (new_line, new_col) = {
            let buf = self.buffer.read();
            let primary = self.primary_position();
            let offset = buf.position_to_offset(primary.line, primary.column).min(buf.len());
            let pos = buf.offset_to_position(offset);
            let lang = self.detected_language_id();
            for &(edit_line, delta) in &fold_shifts {
                self.folding_model.shift_lines_for_edit(edit_line, delta);
            }
            if !self.is_large_file() {
                self.folding_model.recompute(&buf, lang.as_deref());
            }
            commands::adjust_anchor_offset_for_byte_edits(
                &mut self.selection_anchor_offset,
                &applied_byte_edits,
                &buf,
            );
            pos
        };
        self.cursor_state.clear_secondary_cursors();
        self.cursor_state.set_primary(Position::new(new_line, new_col));
        let post_sels = self.cursor_state.selections.clone();
        self.record_cursor_undo_snapshot(prev_past_len, pre_sels, post_sels, fold_shifts);
        self.folding_model.unfold_containing(new_line);
        self.bump_folding_layout_epoch();

        let min_line_opt = (min_affected_line != usize::MAX).then_some(min_affected_line);
        self.sync_highlighter_on_byte_edits(&applied_byte_edits, min_line_opt);
        self.clamp_scroll_top();
        self.refresh_merge_conflicts_for_edit(min_line_opt.unwrap_or(0), max_affected_line);
        self.sync_document_dirty_state();
        true
    }

    pub fn replace_current(&mut self) -> bool {
        if self.find_replace.error.is_some()
            || self.find_replace.query.is_empty()
            || self.find_replace.matches.is_empty()
        {
            return false;
        }
        let idx = self
            .find_replace
            .current_match
            .unwrap_or(0)
            .min(self.find_replace.matches.len() - 1);
        let m = self.find_replace.matches[idx].clone();
        let full_text = self.buffer.read().to_string();
        let rep = self
            .find_replace
            .compute_replacement_for_match(&full_text, &m);
        if m.start_offset == m.end_offset {
            let next_origin_in_orig =
                crate::find_replace::advance_past_zero_width(&full_text, m.start_offset);
            if rep.is_empty() {
                self.find_replace.search_origin_offset = next_origin_in_orig;
                self.recompute_find_matches(true);
                return true;
            }
            let next_origin = next_origin_in_orig.saturating_add(rep.len());
            if self.apply_offset_edits(vec![(m.start_offset, m.end_offset, rep)]) {
                self.find_replace.search_origin_offset = next_origin;
                self.recompute_find_matches(true);
                true
            } else {
                false
            }
        } else {
            let after_off = m.start_offset + rep.len();
            if self.apply_offset_edits(vec![(m.start_offset, m.end_offset, rep)]) {
                self.find_replace.search_origin_offset = after_off;
                self.recompute_find_matches(true);
                true
            } else {
                false
            }
        }
    }

    pub fn replace_all(&mut self) -> usize {
        if self.find_replace.error.is_some()
            || self.find_replace.query.is_empty()
            || self.find_replace.matches.is_empty()
        {
            return 0;
        }
        let count = self.find_replace.matches.len();
        let full_text = self.buffer.read().to_string();
        let edits: Vec<(usize, usize, String)> = self
            .find_replace
            .matches
            .iter()
            .map(|m| {
                let rep = self
                    .find_replace
                    .compute_replacement_for_match(&full_text, m);
                (m.start_offset, m.end_offset, rep)
            })
            .collect();
        if self.apply_offset_edits(edits) {
            self.recompute_find_matches(false);
            count
        } else {
            0
        }
    }

    /// Select all current Find matches as independent multi-cursor selections (`Alt+Enter`).
    pub fn select_all_find_matches(&mut self) -> usize {
        if self.find_replace.matches.is_empty() {
            return 0;
        }
        let selections: Vec<Selection> = self
            .find_replace
            .matches
            .iter()
            .take(5_000)
            .map(|m| Selection::new(m.range.start, m.range.end))
            .collect();
        let count = selections.len();
        if count > 0 {
            for sel in &selections {
                self.folding_model.unfold_containing(sel.start().line);
            }
            self.bump_folding_layout_epoch();
            self.cursor_state.selections = selections;
            self.cursor_state.normalize_and_merge();
            if let Some(first) = self.cursor_state.selections.first() {
                self.ensure_line_visible(first.start().line);
            }
        }
        count
    }

    fn resolve_find_selection_scope(&self) -> Option<Range> {
        let primary = self.cursor_state.primary();
        let primary_range = (!primary.is_empty()).then(|| Range::new(primary.start(), primary.end()));
        let current_match_range = self
            .find_replace
            .current_match
            .and_then(|idx| self.find_replace.matches.get(idx))
            .map(|m| m.range);
        if let Some(pr) = primary_range {
            if current_match_range == Some(pr) {
                if let Some(saved) = self.find_replace.selection_scope {
                    return Some(saved);
                }
            }
            return Some(pr);
        }
        self.find_replace.selection_scope
    }

    /// Toggle `Find in Selection` (`Alt+L`), scoping search to the active primary selection
    /// (or the selection captured when Find/Replace opened).
    pub fn toggle_find_in_selection(&mut self) {
        if self.find_replace.find_in_selection {
            self.find_replace.set_find_in_selection(false, None);
        } else if let Some(scope) = self.resolve_find_selection_scope() {
            self.find_replace.set_find_in_selection(true, Some(scope));
        } else {
            self.find_replace.find_in_selection = true;
        }
        self.recompute_find_matches(false);
    }

    fn execute_find_replace_click_action(&mut self, action: FindReplaceAction) {
        match action {
            FindReplaceAction::Close => self.close_find(),
            FindReplaceAction::FindInput => {
                self.find_replace.focus = FindReplaceFocus::FindInput;
            }
            FindReplaceAction::ReplaceInput => {
                self.find_replace.focus = FindReplaceFocus::ReplaceInput;
            }
            FindReplaceAction::MatchCase => {
                self.find_replace.case_sensitive = !self.find_replace.case_sensitive;
                self.recompute_find_matches(true);
            }
            FindReplaceAction::WholeWord => {
                self.find_replace.whole_word = !self.find_replace.whole_word;
                self.recompute_find_matches(true);
            }
            FindReplaceAction::Regex => {
                self.find_replace.is_regex = !self.find_replace.is_regex;
                self.recompute_find_matches(true);
            }
            FindReplaceAction::FindInSelection => {
                self.toggle_find_in_selection();
            }
            FindReplaceAction::PreserveCase => {
                self.find_replace.preserve_case = !self.find_replace.preserve_case;
            }
            FindReplaceAction::PrevMatch => {
                self.find_prev();
            }
            FindReplaceAction::NextMatch => {
                self.find_next();
            }
            FindReplaceAction::SelectAllMatches => {
                self.select_all_find_matches();
            }
            FindReplaceAction::ReplaceOne => {
                self.replace_current();
            }
            FindReplaceAction::ReplaceAll => {
                self.replace_all();
            }
            FindReplaceAction::ToggleReplace => {
                self.find_replace.show_replace = !self.find_replace.show_replace;
            }
            FindReplaceAction::Widget => {}
        }
    }

    /// Snapshot pending edits performed inside the embedded editable Peek View preview buffer.
    pub fn take_peek_preview_edit(&mut self) -> Option<PeekPreviewEdit> {
        self.peek_view.current_preview_edit()
    }

    /// Show a short message at the primary cursor until the next key, click or scroll.
    pub fn show_inline_message(&mut self, text: impl Into<String>) {
        self.inline_message = Some((text.into(), self.primary_position()));
    }

    /// The message shown at the cursor, if it is still showing.
    pub fn visible_inline_message(&self) -> Option<&str> {
        self.inline_message
            .as_ref()
            .filter(|(_, pos)| *pos == self.primary_position())
            .map(|(text, _)| text.as_str())
    }

    /// Set or clear a validation error banner inside the active inline Rename input widget.
    pub fn set_rename_error(&mut self, error: Option<String>) {
        self.rename_input.set_error(error);
    }

    fn cached_minimap_section_headers(&self, buf: &PieceTable) -> Option<Vec<MinimapSectionHeader>> {
        if !self.minimap_state.show_section_headers {
            return Some(Vec::new());
        }
        if buf.len() >= self.large_file_byte_threshold
            || buf.line_count() >= self.large_file_line_threshold
        {
            // Let `render_minimap_extended` extract headers only from sampled viewport rows (O(H)).
            return None;
        }
        let cur_epoch = self.buffer_layout_epoch.load(Ordering::Relaxed);
        let mut guard = self.minimap_section_headers.lock();
        if guard.0 != cur_epoch {
            guard.1 = minimap::scan_section_headers(buf);
            guard.0 = cur_epoch;
        }
        Some(guard.1.clone())
    }

    fn extra_view_zone_y_before_line(
        &self,
        line_idx: usize,
        codelens_zones: &[CodeLensViewZone],
        peek_zone_h: f32,
    ) -> f32 {
        let cl_off = if codelens_zones.is_empty() {
            0.0
        } else {
            codelens_vertical_offset_for_line(codelens_zones, line_idx)
        };
        let peek_off = if peek_zone_h > 0.0 && line_idx > self.peek_view.anchor_line {
            peek_zone_h
        } else {
            0.0
        };
        cl_off + peek_off
    }

    fn view_zone_scroll_base_y(
        &self,
        first_visible_line: usize,
        codelens_zones: &[CodeLensViewZone],
        peek_zone_h: f32,
    ) -> f32 {
        let cl_base: f32 = if codelens_zones.is_empty() {
            0.0
        } else {
            codelens_zones
                .iter()
                .take_while(|z| z.target_line < first_visible_line)
                .map(|z| z.height)
                .sum()
        };
        let peek_base = if peek_zone_h > 0.0 && first_visible_line > self.peek_view.anchor_line {
            peek_zone_h
        } else {
            0.0
        };
        cl_base + peek_base
    }

    // --- Clipboard (`Ctrl+C` / `Ctrl+X` / `Ctrl+V`) ---

    pub fn clipboard_text(&self) -> String {
        if let Some(read_fn) = &self.clipboard_read {
            if let Some(ext) = (read_fn)() {
                return ext;
            }
        }
        self.clipboard_buffer.lock().clone()
    }

    pub fn set_clipboard_text(&self, text: &str) {
        *self.clipboard_buffer.lock() = text.to_string();
        if let Some(write_fn) = &self.clipboard_write {
            (write_fn)(text);
        }
    }

    /// `editor.action.selectAll`: one selection over the whole document.
    pub fn select_all(&mut self) {
        let buf = self.buffer.read();
        let last_line = buf.line_count().saturating_sub(1);
        let last_col = buf
            .get_line_content(last_line)
            .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
        drop(buf);
        self.cursor_state.clear_secondary_cursors();
        self.cursor_state.primary_mut().anchor = Position::new(0, 0);
        self.cursor_state.primary_mut().active = Position::new(last_line, last_col);
    }

    pub fn copy(&mut self) -> Option<String> {
        self.cursor_state.normalize_and_merge();
        let has_non_empty = self.cursor_state.selections.iter().any(|s| !s.is_empty());
        let eol = self.end_of_line().as_str();
        let buf = self.buffer.read();
        if has_non_empty {
            let mut ordered: Vec<&Selection> = self
                .cursor_state
                .selections
                .iter()
                .filter(|s| !s.is_empty())
                .collect();
            ordered.sort_by_key(|s| s.start());
            let mut parts = Vec::with_capacity(ordered.len());
            for sel in ordered {
                let s = sel.start();
                let e = sel.end();
                let s_off = buf.position_to_offset(s.line, s.column);
                let e_off = buf.position_to_offset(e.line, e.column);
                let (so, eo) = if s_off <= e_off { (s_off, e_off) } else { (e_off, s_off) };
                parts.push(buf.get_range(so, eo));
            }
            let joined = parts.join("\n");
            drop(buf);
            self.last_copied_line = None;
            self.set_clipboard_text(&joined);
            Some(joined)
        } else {
            // VS Code parity: empty-selection Ctrl+C copies every distinct cursor line in document order
            let mut lines: Vec<usize> = self
                .cursor_state
                .selections
                .iter()
                .map(|s| s.active.line)
                .collect();
            lines.sort_unstable();
            lines.dedup();
            let mut copied = String::new();
            for line in lines {
                let Some((ls, le)) = buf.get_line_offsets(line) else {
                    continue;
                };
                let line_text = buf.get_range(ls, le);
                copied.push_str(&line_text);
                if !line_text.ends_with('\n') {
                    copied.push_str(eol);
                }
            }
            if copied.is_empty() {
                return None;
            }
            drop(buf);
            self.last_copied_line = Some(copied.clone());
            self.set_clipboard_text(&copied);
            Some(copied)
        }
    }

    pub fn cut(&mut self) -> Option<String> {
        if self.is_read_only {
            return self.copy();
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();
        let has_non_empty = self.cursor_state.selections.iter().any(|s| !s.is_empty());
        if has_non_empty {
            let copied = self.copy();
            self.delete_selection();
            return copied;
        }

        // Multi-cursor empty-selection Ctrl+X: copy all distinct cursor lines and delete them atomically
        let copied = self.copy()?;
        let _ = self.delete_lines();
        Some(copied)
    }

    pub fn paste(&mut self) -> bool {
        if self.is_read_only {
            self.show_inline_message(READ_ONLY_EDIT_MESSAGE);
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let text = self.clipboard_text();
        if text.is_empty() {
            return false;
        }

        let is_line_paste = self.cursor_state.selections.len() == 1
            && self.cursor_state.primary().is_empty()
            && self.last_copied_line.as_deref() == Some(text.as_str());

        if is_line_paste {
            let pos = self.primary_position();
            let line_start = {
                let buf = self.buffer.read();
                buf.get_line_offsets(pos.line).map_or(0, |(s, _)| s)
            };
            let eol = self.end_of_line().as_str();
            let to_insert = if text.ends_with('\n') {
                text
            } else {
                format!("{text}{eol}")
            };
            let added_lines = to_insert.bytes().filter(|&b| b == b'\n').count();
            if self.apply_offset_edits(vec![(line_start, line_start, to_insert)]) {
                let buf = self.buffer.read();
                let new_line = (pos.line + added_lines).min(buf.line_count().saturating_sub(1));
                let line_str = buf.get_line_content(new_line).unwrap_or_default();
                let col = clamp_utf16_col(&line_str, pos.column);
                drop(buf);
                self.cursor_state.set_primary(Position::new(new_line, col));
                return true;
            }
            return false;
        }

        self.cursor_state.normalize_and_merge();
        let num_sels = self.cursor_state.selections.len();

        // Multi-cursor line distribution: when pasted line count matches cursor count,
        // distribute line `i` to the `i`-th cursor in document order (VS Code parity).
        if num_sels > 1 {
            let mut raw_lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
            if raw_lines.len() == num_sels + 1 && raw_lines.last() == Some(&"") {
                raw_lines.pop();
            }
            if raw_lines.len() == num_sels {
                let mut order: Vec<usize> = (0..num_sels).collect();
                order.sort_by_key(|&i| self.cursor_state.selections[i].start());
                let entries: Vec<(usize, usize, usize, String, bool)> = {
                    let buf = self.buffer.read();
                    order
                        .iter()
                        .enumerate()
                        .map(|(line_i, &sel_idx)| {
                            let sel = &self.cursor_state.selections[sel_idx];
                            let s = sel.start();
                            let e = sel.end();
                            let so = buf.position_to_offset(s.line, s.column);
                            let eo = buf.position_to_offset(e.line, e.column);
                            (
                                sel_idx,
                                so.min(eo),
                                so.max(eo),
                                raw_lines[line_i].to_string(),
                                true,
                            )
                        })
                        .collect()
                };
                return self.apply_cursor_edits(entries);
            }
        }

        // Auto-indent on multiline paste when pasting into an indented line.
        let eol = self.end_of_line().as_str();
        if self.auto_indent_on_paste && (text.contains('\n') || text.contains('\r')) {
            let entries: Vec<(usize, usize, usize, String, bool)> = {
                let buf = self.buffer.read();
                self.cursor_state
                    .selections
                    .iter()
                    .enumerate()
                    .map(|(idx, sel)| {
                        let s = sel.start();
                        let e = sel.end();
                        let so = buf.position_to_offset(s.line, s.column);
                        let eo = buf.position_to_offset(e.line, e.column);
                        let line_content = buf.get_line_content(s.line).unwrap_or_default();
                        let byte_col = utf16_col_to_byte_offset(&line_content, s.column)
                            .min(line_content.len());
                        let prefix = &line_content[..byte_col];
                        let adjusted = if !prefix.is_empty()
                            && prefix.chars().all(|c| c == ' ' || c == '\t')
                        {
                            reindent_pasted_multiline(&text, prefix, eol)
                        } else {
                            normalize_text_eol(&text, eol)
                        };
                        (idx, so.min(eo), so.max(eo), adjusted, true)
                    })
                    .collect()
            };
            return self.apply_cursor_edits(entries);
        }

        let normalized = normalize_text_eol(&text, eol);
        self.insert_text(&normalized);
        true
    }

    // --- Line Range Helpers, Comments, Move/Duplicate, Indent/Outdent ---

    fn selected_line_range(&self) -> (usize, usize) {
        let primary = self.cursor_state.primary();
        let start = primary.start();
        let end = primary.end();
        let end_line = if end.line > start.line && end.column == 0 {
            end.line - 1
        } else {
            end.line
        };
        (start.line, end_line)
    }

    fn effective_comment_config(&self) -> CommentConfig {
        if let Some(cfg) = &self.custom_comment_config {
            return cfg.clone();
        }
        if let Some(lang_cfg) = &self.language_config {
            if let Some(cc) = lang_cfg.to_comment_config() {
                return cc;
            }
        }
        let lang = self
            .detected_language_id()
            .unwrap_or_else(|| "plaintext".to_string());
        comments::comment_config_for_language(&lang)
    }

    /// Build a full VS Code [`SnippetContext`] populated from this `EditorView`, its attached
    /// `TextDocument`, workspace context, comment config, and clipboard.
    pub fn build_snippet_context(&self) -> SnippetContext {
        let primary = self.cursor_state.primary().clone();
        let (sel_start, sel_end) = if primary.is_empty() {
            (primary.active, primary.active)
        } else {
            (primary.start(), primary.end())
        };
        let buf = self.buffer.read();
        let s_off = buf.position_to_offset(sel_start.line, sel_start.column);
        let e_off = buf.position_to_offset(sel_end.line, sel_end.column);
        let selected = if e_off > s_off {
            buf.get_range(s_off, e_off)
        } else {
            String::new()
        };
        let line_txt = buf.get_line_content(sel_start.line).unwrap_or_default();
        drop(buf);
        let path = self.document.as_ref().and_then(|d| d.read().path.clone());
        let word = self.word_at_position(sel_start);
        let clip = self
            .clipboard_read
            .as_ref()
            .and_then(|f| f())
            .unwrap_or_else(|| self.clipboard_buffer.lock().clone());
        let mut ctx = SnippetContext::from_editor(
            path.as_deref(),
            sel_start.line,
            &line_txt,
            &selected,
            &word,
            &clip,
        )
        .with_workspace(
            self.workspace_folder.as_deref(),
            self.workspace_name.as_deref(),
        )
        .with_cursor_index(0);
        let cc = self.effective_comment_config();
        if let Some(lc) = &cc.line_comment {
            ctx.line_comment = lc.clone();
        }
        if let Some((bs, be)) = &cc.block_comment {
            ctx.block_comment_start = bs.clone();
            ctx.block_comment_end = be.clone();
        }
        ctx
    }

    /// Insert and activate a TextMate snippet session at the current cursor/selection.
    pub fn insert_snippet(&mut self, template: &str, ctx: Option<SnippetContext>) -> bool {
        let primary = self.cursor_state.primary().clone();
        let (sel_start, sel_end) = if primary.is_empty() {
            (primary.active, primary.active)
        } else {
            (primary.start(), primary.end())
        };
        let mut resolved_ctx = ctx.unwrap_or_else(|| self.build_snippet_context());
        let cc = self.effective_comment_config();
        if resolved_ctx.line_comment.is_empty() {
            if let Some(lc) = &cc.line_comment {
                resolved_ctx.line_comment = lc.clone();
            }
        }
        if resolved_ctx.block_comment_start.is_empty() {
            if let Some((bs, be)) = &cc.block_comment {
                resolved_ctx.block_comment_start = bs.clone();
                resolved_ctx.block_comment_end = be.clone();
            }
        }

        let mut expanded = expand_snippet_with_context(template, &resolved_ctx);
        if self.end_of_line() == EndOfLine::Crlf {
            convert_expanded_snippet_to_crlf(&mut expanded);
        }
        let ins_text = expanded.text.clone();
        let insert_off = {
            let buf = self.buffer.read();
            buf.position_to_offset(sel_start.line, sel_start.column)
        };
        let e_off = {
            let buf = self.buffer.read();
            buf.position_to_offset(sel_end.line, sel_end.column)
        };
        self.snippet_session = None;
        if !self.apply_offset_edits(vec![(insert_off, e_off, ins_text)]) {
            return false;
        }
        if let Some(session) = SnippetSession::from_expanded(insert_off, expanded) {
            if let Some((s, e)) = session.active_primary_span() {
                let buf = self.buffer.read();
                let p_s = buf.offset_to_position(s.min(buf.len()));
                let p_e = buf.offset_to_position(e.min(buf.len()));
                *self.cursor_state.primary_mut() =
                    Selection::new(Position::new(p_s.0, p_s.1), Position::new(p_e.0, p_e.1));
            }
            self.snippet_session = Some(session);
        }
        true
    }

    fn select_active_snippet_tabstop(&mut self) {
        if let Some(session) = &self.snippet_session {
            if let Some((s, e)) = session.active_primary_span() {
                let buf = self.buffer.read();
                let p_s = buf.offset_to_position(s.min(buf.len()));
                let p_e = buf.offset_to_position(e.min(buf.len()));
                self.cursor_state.clear_secondary_cursors();
                *self.cursor_state.primary_mut() =
                    Selection::new(Position::new(p_s.0, p_s.1), Position::new(p_e.0, p_e.1));
            }
        }
    }

    /// Apply a choice index inside the active snippet tabstop's choice dropdown (`${1|a,b,c|}`).
    pub fn apply_snippet_choice(&mut self, choice_idx: usize) -> bool {
        let Some(mut session) = self.snippet_session.take() else {
            return false;
        };
        let Some(edits) = session.apply_choice(choice_idx) else {
            self.snippet_session = Some(session);
            return false;
        };
        if !edits.is_empty() {
            self.in_snippet_mirror_sync = true;
            let _ = self.apply_offset_edits(edits);
            self.in_snippet_mirror_sync = false;
        }
        let span = session.active_primary_span();
        if !session.finished {
            self.snippet_session = Some(session);
        }
        if let Some((s, e)) = span {
            let buf = self.buffer.read();
            let p_s = buf.offset_to_position(s.min(buf.len()));
            let p_e = buf.offset_to_position(e.min(buf.len()));
            self.cursor_state.clear_secondary_cursors();
            *self.cursor_state.primary_mut() =
                Selection::new(Position::new(p_s.0, p_s.1), Position::new(p_e.0, p_e.1));
        }
        true
    }

    /// Synchronize active [`SnippetSession`] tabstops and mirrors (including transformed mirrors
    /// positioned before or after the primary site) for a single-cursor buffer edit.
    fn sync_snippet_session_for_edit(&mut self, edit_start: usize, edit_end: usize, inserted: &str) {
        if self.in_snippet_mirror_sync {
            return;
        }
        let Some(mut session) = self.snippet_session.take() else {
            return;
        };
        let cursor_after_edit = {
            let p = self.primary_position();
            self.buffer.read().position_to_offset(p.line, p.column)
        };
        let maybe_mirrors = {
            let buf = self.buffer.read();
            session.apply_edit_op(edit_start, edit_end, inserted, |s, e| {
                let len = buf.len();
                buf.get_range(s.min(len), e.min(len))
            })
        };
        let Some(mirror_edits) = maybe_mirrors else {
            session.finish();
            return;
        };
        if !mirror_edits.is_empty() {
            let shift_before: isize = mirror_edits
                .iter()
                .filter(|(ms, _, _)| *ms < cursor_after_edit)
                .map(|(ms, me, rep)| rep.len() as isize - (me - ms) as isize)
                .sum();
            self.in_snippet_mirror_sync = true;
            let _ = self.apply_offset_edits(mirror_edits);
            self.in_snippet_mirror_sync = false;
            let final_cursor_off = (cursor_after_edit as isize + shift_before).max(0) as usize;
            let buf = self.buffer.read();
            let pos = buf.offset_to_position(final_cursor_off.min(buf.len()));
            self.cursor_state
                .set_primary(Position::new(pos.0, pos.1));
        }
        if !session.finished {
            self.snippet_session = Some(session);
        }
    }

    fn handle_enter_with_language_config(&mut self) {
        if self.is_read_only {
            return;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let eol = self.end_of_line().as_str();
        let Some(cfg) = self.language_config.clone() else {
            self.insert_text(eol);
            self.maybe_trigger_format_on_type('\n');
            return;
        };

        let indent_unit = self.indent_unit();
        let mut back_bytes_by_sel: Vec<usize> = Vec::with_capacity(self.cursor_state.selections.len());
        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let s = sel.start();
                    let e = sel.end();
                    let so = buf.position_to_offset(s.line, s.column);
                    let eo = buf.position_to_offset(e.line, e.column);
                    let line = buf.get_line_content(s.line).unwrap_or_default();
                    let prev_line = s
                        .line
                        .checked_sub(1)
                        .and_then(|pl| buf.get_line_content(pl))
                        .unwrap_or_default();
                    let b_start = utf16_col_to_byte_offset(&line, s.column).min(line.len());
                    let b_end = if s.line == e.line {
                        utf16_col_to_byte_offset(&line, e.column).min(line.len())
                    } else {
                        line.len()
                    };
                    let before = if line.is_char_boundary(b_start) {
                        &line[..b_start]
                    } else {
                        &line
                    };
                    let after = if s.line == e.line && line.is_char_boundary(b_end) {
                        &line[b_end..]
                    } else {
                        ""
                    };
                    let (raw_ins, raw_back) =
                        cfg.compute_enter_action_with_prev(before, after, &prev_line, &indent_unit);
                    let (ins_text, adj_back) = adapt_enter_action_eol(&raw_ins, raw_back, eol);
                    back_bytes_by_sel.push(adj_back);
                    (idx, so.min(eo), so.max(eo), ins_text, true)
                })
                .collect()
        };

        if self.apply_cursor_edits(entries) && back_bytes_by_sel.iter().any(|&b| b > 0) {
            let buf = self.buffer.read();
            for (sel, back_bytes) in self
                .cursor_state
                .selections
                .iter_mut()
                .zip(back_bytes_by_sel)
            {
                if back_bytes > 0 {
                    let cur_off = buf.position_to_offset(sel.active.line, sel.active.column);
                    let target_off = cur_off.saturating_sub(back_bytes);
                    let (l, c) = buf.offset_to_position(target_off);
                    *sel = Selection::cursor(Position::new(l, c));
                }
            }
            drop(buf);
            self.cursor_state.normalize_and_merge();
        }
        self.maybe_trigger_format_on_type('\n');
    }

    pub fn toggle_line_comment(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let cfg = self.effective_comment_config();
        let (edits, line_shifts) = {
            let buf = self.buffer.read();
            comments::compute_toggle_line_comment_edits_for_blocks(&buf, &blocks, &cfg)
        };
        if edits.is_empty() {
            return false;
        }
        let single_had_selection =
            orig_sels.len() == 1 && !orig_sels[0].is_empty();
        let single_range = self.selected_line_range();
        if self.apply_offset_edits(edits) {
            let buf = self.buffer.read();
            if single_had_selection {
                let (saved_start_line, saved_end_line) = single_range;
                let end_len = buf
                    .get_line_content(saved_end_line)
                    .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                *self.cursor_state.primary_mut() = Selection::new(
                    Position::new(saved_start_line, 0),
                    Position::new(saved_end_line, end_len),
                );
            } else {
                let shift_pos = |p: Position| {
                    let delta = line_shifts
                        .iter()
                        .find(|&&(l, _)| l == p.line)
                        .map_or(0, |&(_, d)| d);
                    let new_col = (p.column as isize + delta).max(0) as usize;
                    let content = buf.get_line_content(p.line).unwrap_or_default();
                    Position::new(p.line, clamp_utf16_col(&content, new_col))
                };
                self.cursor_state.selections = orig_sels
                    .iter()
                    .map(|sel| Selection::new(shift_pos(sel.anchor), shift_pos(sel.active)))
                    .collect();
            }
            drop(buf);
            self.cursor_state.normalize_and_merge();
            true
        } else {
            false
        }
    }

    pub fn toggle_block_comment(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        let cfg = self.effective_comment_config();
        let Some((open, close)) = cfg.block_comment else {
            return self.toggle_line_comment();
        };
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let targets: Vec<(usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            let mut raw: Vec<(usize, usize, bool)> = self
                .cursor_state
                .selections
                .iter()
                .map(|sel| {
                    if sel.is_empty() {
                        let (ls, le) = buf.get_line_offsets(sel.active.line).unwrap_or((0, 0));
                        let content_len = buf
                            .get_line_content(sel.active.line)
                            .map_or(0, |s| s.len());
                        (ls, (ls + content_len).min(le), false)
                    } else {
                        let s = sel.start();
                        let e = sel.end();
                        let so = buf.position_to_offset(s.line, s.column);
                        let eo = buf.position_to_offset(e.line, e.column);
                        (so.min(eo), so.max(eo), true)
                    }
                })
                .collect();
            raw.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
            let mut disjoint: Vec<(usize, usize, bool)> = Vec::with_capacity(raw.len());
            for (so, eo, had_sel) in raw {
                if let Some(prev) = disjoint.last() {
                    if (prev.0 == so && prev.1 == eo) || so < prev.1 {
                        continue;
                    }
                }
                disjoint.push((so, eo, had_sel));
            }
            disjoint
                .into_iter()
                .map(|(so, eo, had_sel)| {
                    let selected = buf.get_range(so, eo);
                    let trimmed = selected.trim();
                    let replacement = if trimmed.starts_with(open.as_str())
                        && trimmed.ends_with(close.as_str())
                        && trimmed.len() >= open.len() + close.len()
                    {
                        let inner = &trimmed[open.len()..trimmed.len() - close.len()];
                        inner.trim().to_string()
                    } else {
                        format!("{open} {selected} {close}")
                    };
                    (so, eo, replacement, had_sel)
                })
                .collect()
        };
        if targets.is_empty() {
            return false;
        }

        let mut shift: isize = 0;
        let mut post_spans: Vec<(usize, usize, bool)> = Vec::with_capacity(targets.len());
        let mut edits: Vec<(usize, usize, String)> = Vec::with_capacity(targets.len());
        for (so, eo, rep, had_sel) in targets {
            let new_s = (so as isize + shift).max(0) as usize;
            let new_e = new_s + rep.len();
            post_spans.push((new_s, new_e, had_sel));
            shift += rep.len() as isize - (eo - so) as isize;
            edits.push((so, eo, rep));
        }
        if !self.apply_offset_edits(edits) {
            return false;
        }
        let new_sels: Vec<Selection> = {
            let buf = self.buffer.read();
            post_spans
                .into_iter()
                .map(|(s, e, had_sel)| {
                    let (sl, sc) = buf.offset_to_position(s.min(buf.len()));
                    let (el, ec) = buf.offset_to_position(e.min(buf.len()));
                    if had_sel {
                        Selection::new(Position::new(sl, sc), Position::new(el, ec))
                    } else {
                        Selection::cursor(Position::new(el, ec))
                    }
                })
                .collect()
        };
        self.cursor_state.selections = new_sels;
        self.cursor_state.normalize_and_merge();
        true
    }

    pub fn move_lines_up(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        if blocks.is_empty() {
            return false;
        }

        let (edits, moved_blocks) = {
            let buf = self.buffer.read();
            let line_count = buf.line_count();
            let mut edits: Vec<(usize, usize, String)> = Vec::new();
            let mut moved: Vec<(usize, usize)> = Vec::new();
            let mut prev_occupied_end: Option<usize> = None;

            for &(start_line, end_line) in &blocks {
                if start_line == 0 || end_line >= line_count {
                    prev_occupied_end = Some(end_line);
                    continue;
                }
                if prev_occupied_end.is_some_and(|pe| start_line - 1 <= pe) {
                    prev_occupied_end = Some(end_line);
                    continue;
                }
                let Some((rs, prev_end)) = buf.get_line_offsets(start_line - 1) else {
                    continue;
                };
                let prev_raw = buf.get_range(rs, prev_end);
                let eol = if prev_raw.ends_with("\r\n") { "\r\n" } else { "\n" };
                let prev_content = buf.get_line_content(start_line - 1).unwrap_or_default();
                let (_, end_raw_off) = buf.get_line_offsets(end_line).unwrap_or((rs, buf.len()));
                let end_raw = buf.get_range(rs, end_raw_off);
                let tail_eol_len = if end_line + 1 < line_count {
                    if end_raw.ends_with("\r\n") {
                        2
                    } else if end_raw.ends_with('\n') {
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                let re = end_raw_off - tail_eol_len;
                let mut moved_parts: Vec<String> = (start_line..=end_line)
                    .map(|l| buf.get_line_content(l).unwrap_or_default())
                    .collect();
                moved_parts.push(prev_content);
                edits.push((rs, re, moved_parts.join(eol)));
                moved.push((start_line, end_line));
                prev_occupied_end = Some(end_line);
            }
            (edits, moved)
        };

        if edits.is_empty() || !self.apply_offset_edits(edits) {
            return false;
        }
        let shift_pos = |p: Position| {
            if moved_blocks.iter().any(|&(s, e)| p.line >= s && p.line <= e) {
                Position::new(p.line.saturating_sub(1), p.column)
            } else {
                p
            }
        };
        self.cursor_state.selections = orig_sels
            .iter()
            .map(|sel| Selection::new(shift_pos(sel.anchor), shift_pos(sel.active)))
            .collect();
        self.cursor_state.normalize_and_merge();
        true
    }

    pub fn move_lines_down(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        if blocks.is_empty() {
            return false;
        }

        let (edits, moved_blocks) = {
            let buf = self.buffer.read();
            let line_count = buf.line_count();
            let mut edits: Vec<(usize, usize, String)> = Vec::new();
            let mut moved: Vec<(usize, usize)> = Vec::new();
            let mut next_occupied_start: Option<usize> = None;

            for &(start_line, end_line) in blocks.iter().rev() {
                if end_line + 1 >= line_count {
                    next_occupied_start = Some(start_line);
                    continue;
                }
                if next_occupied_start.is_some_and(|ns| end_line + 1 >= ns) {
                    next_occupied_start = Some(start_line);
                    continue;
                }
                let Some((rs, first_end)) = buf.get_line_offsets(start_line) else {
                    continue;
                };
                let first_raw = buf.get_range(rs, first_end);
                let eol = if first_raw.ends_with("\r\n") { "\r\n" } else { "\n" };
                let next_line = end_line + 1;
                let next_content = buf.get_line_content(next_line).unwrap_or_default();
                let (_, next_end_off) = buf.get_line_offsets(next_line).unwrap_or((rs, buf.len()));
                let next_raw = buf.get_range(rs, next_end_off);
                let tail_eol_len = if next_line + 1 < line_count {
                    if next_raw.ends_with("\r\n") {
                        2
                    } else if next_raw.ends_with('\n') {
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                let re = next_end_off - tail_eol_len;
                let mut moved_parts = vec![next_content];
                for l in start_line..=end_line {
                    moved_parts.push(buf.get_line_content(l).unwrap_or_default());
                }
                edits.push((rs, re, moved_parts.join(eol)));
                moved.push((start_line, end_line));
                next_occupied_start = Some(start_line);
            }
            (edits, moved)
        };

        if edits.is_empty() || !self.apply_offset_edits(edits) {
            return false;
        }
        let shift_pos = |p: Position| {
            if moved_blocks.iter().any(|&(s, e)| p.line >= s && p.line <= e) {
                Position::new(p.line + 1, p.column)
            } else {
                p
            }
        };
        self.cursor_state.selections = orig_sels
            .iter()
            .map(|sel| Selection::new(shift_pos(sel.anchor), shift_pos(sel.active)))
            .collect();
        self.cursor_state.normalize_and_merge();
        true
    }

    pub fn duplicate_lines_up(&mut self) -> bool {
        self.duplicate_lines_impl(false)
    }

    pub fn duplicate_lines_down(&mut self) -> bool {
        self.duplicate_lines_impl(true)
    }

    fn duplicate_lines_impl(&mut self, move_cursor_down: bool) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let default_eol = self.end_of_line().as_str();
        let edits: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            let line_count = buf.line_count();
            let mut out = Vec::with_capacity(blocks.len());
            for &(start_line, end_line) in &blocks {
                if end_line >= line_count {
                    continue;
                }
                let Some((rs, first_end)) = buf.get_line_offsets(start_line) else {
                    continue;
                };
                let first_raw = buf.get_range(rs, first_end);
                let eol = if first_raw.ends_with("\r\n") {
                    "\r\n"
                } else if first_raw.ends_with('\n') {
                    "\n"
                } else {
                    default_eol
                };
                let (_, end_raw_off) = buf.get_line_offsets(end_line).unwrap_or((rs, buf.len()));
                let end_raw = buf.get_range(rs, end_raw_off);
                let tail_eol_len = if end_line + 1 < line_count {
                    if end_raw.ends_with("\r\n") {
                        2
                    } else if end_raw.ends_with('\n') {
                        1
                    } else {
                        0
                    }
                } else {
                    0
                };
                let re = end_raw_off - tail_eol_len;
                let block: Vec<String> = (start_line..=end_line)
                    .map(|l| buf.get_line_content(l).unwrap_or_default())
                    .collect();
                let joined = block.join(eol);
                out.push((rs, re, format!("{joined}{eol}{joined}")));
            }
            out
        };

        if edits.is_empty() || !self.apply_offset_edits(edits) {
            return false;
        }
        let shift_pos = |p: Position| {
            let mut added_above = 0usize;
            for &(s, e) in &blocks {
                let block_len = e - s + 1;
                if e < p.line {
                    added_above += block_len;
                } else if s <= p.line && p.line <= e {
                    if move_cursor_down {
                        added_above += block_len;
                    }
                    break;
                }
            }
            Position::new(p.line + added_above, p.column)
        };
        self.cursor_state.selections = orig_sels
            .iter()
            .map(|sel| Selection::new(shift_pos(sel.anchor), shift_pos(sel.active)))
            .collect();
        self.cursor_state.normalize_and_merge();
        true
    }

    pub fn indent_selection(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let any_multiline = self
            .cursor_state
            .selections
            .iter()
            .any(|s| s.start().line != s.end().line);
        if !any_multiline {
            let unit = self.indent_unit();
            self.insert_text(&unit);
            return true;
        }
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        let unit = self.indent_unit();
        let unit_utf16_len: usize = unit.chars().map(|c| c.len_utf16()).sum();
        let mut indented_lines: BTreeSet<usize> = BTreeSet::new();
        let edits: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            let mut out = Vec::new();
            for &(start_line, end_line) in &blocks {
                for l in start_line..=end_line {
                    if let Some((ls, _)) = buf.get_line_offsets(l) {
                        indented_lines.insert(l);
                        out.push((ls, ls, unit.clone()));
                    }
                }
            }
            out
        };
        if self.apply_offset_edits(edits) {
            let adj = |p: Position, is_block_start: bool| {
                if indented_lines.contains(&p.line) && (p.column > 0 || is_block_start) {
                    Position::new(p.line, p.column + unit_utf16_len)
                } else {
                    p
                }
            };
            self.cursor_state.selections = orig_sels
                .iter()
                .map(|sel| {
                    let s_line = sel.start().line;
                    Selection::new(
                        adj(sel.anchor, sel.anchor.line == s_line),
                        adj(sel.active, sel.active.line == s_line),
                    )
                })
                .collect();
            self.cursor_state.normalize_and_merge();
            true
        } else {
            false
        }
    }

    pub fn outdent_selection(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        let mut edits = Vec::new();
        let mut removed_per_line: Vec<(usize, usize)> = Vec::new();
        {
            let buf = self.buffer.read();
            for &(start_line, end_line) in &blocks {
                for l in start_line..=end_line {
                    let Some((ls, _)) = buf.get_line_offsets(l) else {
                        continue;
                    };
                    let content = buf.get_line_content(l).unwrap_or_default();
                    let remove_bytes = if content.starts_with('\t') {
                        1
                    } else {
                        content
                            .bytes()
                            .take(self.tab_size.max(1))
                            .take_while(|&b| b == b' ')
                            .count()
                    };
                    if remove_bytes > 0 {
                        edits.push((ls, ls + remove_bytes, String::new()));
                        removed_per_line.push((l, remove_bytes));
                    }
                }
            }
        }
        if edits.is_empty() {
            return false;
        }
        if self.apply_offset_edits(edits) {
            let adj = |p: Position| {
                let removed = removed_per_line
                    .iter()
                    .find(|&&(l, _)| l == p.line)
                    .map_or(0, |&(_, r)| r);
                Position::new(p.line, p.column.saturating_sub(removed))
            };
            self.cursor_state.selections = orig_sels
                .iter()
                .map(|sel| Selection::new(adj(sel.anchor), adj(sel.active)))
                .collect();
            self.cursor_state.normalize_and_merge();
            true
        } else {
            false
        }
    }

    // --- Bracket Auto-Close, Overtype, Outdent on `}`, & Matching Highlight ---

    fn handle_char_input_with_brackets(&mut self, s: &str) {
        if self.is_read_only {
            return;
        }
        if s.chars().count() != 1 {
            self.insert_text(s);
            return;
        }
        let ch = s.chars().next().unwrap();

        // 1. Real-time electric outdent via `decreaseIndentPattern` (`}`, `end`, `elif`, etc.)
        //    or fallback `}` outdent when no language configuration is attached.
        if self.cursor_state.selections.iter().all(|sel| sel.is_empty()) {
            let lang_cfg = self.language_config.clone();
            let outdent_entries: Vec<(usize, usize, usize, String, bool)> = {
                let buf = self.buffer.read();
                let mut out = Vec::new();
                let mut any_outdented = false;
                for (idx, sel) in self.cursor_state.selections.iter().enumerate() {
                    let line = buf.get_line_content(sel.active.line).unwrap_or_default();
                    let byte_col =
                        utf16_col_to_byte_offset(&line, sel.active.column).min(line.len());
                    let prefix = &line[..byte_col];
                    let suffix = &line[byte_col..];
                    let off = buf.position_to_offset(sel.active.line, sel.active.column);
                    let next_is_brace =
                        ch == '}' && self.auto_closing_brackets && buf.get_byte(off) == Some(b'}');
                    let leading_ws_len = line
                        .bytes()
                        .take_while(|&b| b == b' ' || b == b'\t')
                        .count();
                    let removable_ws = leading_ws_len.min(byte_col);
                    let should_outdent = if next_is_brace || removable_ws == 0 {
                        false
                    } else if let Some(ref cfg) = lang_cfg {
                        let hypothetical = format!("{prefix}{ch}{suffix}");
                        !cfg.should_decrease_indent(&line)
                            && cfg.should_decrease_indent(&hypothetical)
                    } else {
                        ch == '}'
                            && !prefix.is_empty()
                            && prefix.chars().all(|c| c == ' ' || c == '\t')
                    };
                    if should_outdent {
                        let ws_slice = &line[..removable_ws];
                        let remove = if ws_slice.ends_with('\t') {
                            1
                        } else {
                            let trailing_spaces =
                                ws_slice.bytes().rev().take_while(|&b| b == b' ').count();
                            trailing_spaces.min(self.tab_size.max(1))
                        };
                        if remove > 0 {
                            any_outdented = true;
                            let line_start_off =
                                buf.get_line_offsets(sel.active.line).map_or(off, |(ls, _)| ls);
                            let replaced_prefix = format!(
                                "{}{}{ch}",
                                &line[..removable_ws - remove],
                                &line[removable_ws..byte_col]
                            );
                            out.push((idx, line_start_off, off, replaced_prefix, true));
                            continue;
                        }
                    }
                    out.push((idx, off, off, ch.to_string(), true));
                }
                if any_outdented {
                    out
                } else {
                    Vec::new()
                }
            };
            if !outdent_entries.is_empty() {
                self.undo_stack.push_undo_stop();
                self.apply_cursor_edits(outdent_entries);
                self.maybe_trigger_format_on_type(ch);
                return;
            }
        }

        // 2. Multi-cursor closing-bracket overtype: skip over auto-closed closer if every cursor sits before it.
        if self.auto_closing_brackets
            && matches!(ch, ')' | ']' | '}' | '"' | '\'')
            && self.cursor_state.selections.iter().all(|sel| sel.is_empty())
        {
            let can_overtype_all = {
                let buf = self.buffer.read();
                self.cursor_state.selections.iter().all(|sel| {
                    let off = buf.position_to_offset(sel.active.line, sel.active.column);
                    let next_byte = buf.get_byte(off);
                    let is_auto_closed = self.auto_closed_offsets.contains(&off);
                    next_byte == Some(ch as u8)
                        && (is_auto_closed || matches!(ch, ')' | ']' | '}'))
                })
            };
            if can_overtype_all {
                let next_sels: Vec<Selection> = {
                    let buf = self.buffer.read();
                    self.cursor_state
                        .selections
                        .iter()
                        .map(|sel| {
                            let off = buf.position_to_offset(sel.active.line, sel.active.column);
                            self.auto_closed_offsets.remove(&off);
                            let (l, c) = buf.offset_to_position(off + 1);
                            Selection::cursor(Position::new(l, c))
                        })
                        .collect()
                };
                self.cursor_state.selections = next_sels;
                self.cursor_state.normalize_and_merge();
                self.maybe_trigger_format_on_type(ch);
                return;
            }
        }

        // 3. Multi-cursor surrounding pair wrap when selections are non-empty under a language configuration.
        if self.auto_closing_brackets
            && self.cursor_state.selections.iter().any(|sel| !sel.is_empty())
        {
            if let Some(close_str) = self
                .language_config
                .as_ref()
                .and_then(|c| c.matching_surrounding_pair(ch))
                .map(ToString::to_string)
            {
                let open_len = ch.len_utf8();
                let mut raw: Vec<(usize, usize, usize, String)> = {
                    let buf = self.buffer.read();
                    self.cursor_state
                        .selections
                        .iter()
                        .enumerate()
                        .map(|(idx, sel)| {
                            let sp = sel.start();
                            let ep = sel.end();
                            let so = buf.position_to_offset(sp.line, sp.column);
                            let eo = buf.position_to_offset(ep.line, ep.column);
                            let (a, b) = (so.min(eo), so.max(eo));
                            let inner = buf.get_range(a, b);
                            let wrapped = if b > a {
                                format!("{ch}{inner}{close_str}")
                            } else {
                                format!("{ch}{close_str}")
                            };
                            (idx, a, b, wrapped)
                        })
                        .collect()
                };
                raw.sort_by_key(|t| t.1);
                let mut shift: isize = 0;
                let mut inner_spans: Vec<(usize, usize, usize)> = Vec::with_capacity(raw.len());
                let mut edits: Vec<(usize, usize, String)> = Vec::with_capacity(raw.len());
                for (idx, a, b, wrapped) in raw {
                    let new_inner_start = (a as isize + shift) as usize + open_len;
                    let new_inner_end = new_inner_start + (b - a);
                    inner_spans.push((idx, new_inner_start, new_inner_end));
                    shift += wrapped.len() as isize - (b - a) as isize;
                    edits.push((a, b, wrapped));
                }
                if self.apply_offset_edits(edits) {
                    inner_spans.sort_by_key(|t| t.0);
                    let new_sels: Vec<Selection> = {
                        let buf = self.buffer.read();
                        inner_spans
                            .into_iter()
                            .map(|(_, s, e)| {
                                let (sl, sc) = buf.offset_to_position(s.min(buf.len()));
                                let (el, ec) = buf.offset_to_position(e.min(buf.len()));
                                Selection::new(Position::new(sl, sc), Position::new(el, ec))
                            })
                            .collect()
                    };
                    self.cursor_state.selections = new_sels;
                    self.cursor_state.normalize_and_merge();
                    self.maybe_trigger_format_on_type(ch);
                    return;
                }
            }
        }

        // 4. Multi-cursor auto-close pairs for empty cursors (enforcing `notIn` & `autoCloseBefore`).
        if self.auto_closing_brackets
            && self.cursor_state.selections.iter().all(|sel| sel.is_empty())
        {
            let mut open_buf = [0u8; 4];
            let open_str: &str = ch.encode_utf8(&mut open_buf);
            let pair_close: Option<String> = if let Some(ref cfg) = self.language_config {
                let mut resolved: Option<String> = None;
                let mut all_allowed = true;
                for sel in &self.cursor_state.selections {
                    let (char_after, byte_col) = {
                        let buf = self.buffer.read();
                        let line = buf.get_line_content(sel.active.line).unwrap_or_default();
                        let bc = utf16_col_to_byte_offset(&line, sel.active.column).min(line.len());
                        let next_c = line.get(bc..).and_then(|rest| rest.chars().next());
                        (next_c, bc)
                    };
                    let scope = self.active_token_scope_at(sel.active.line, byte_col);
                    if let Some(close_s) = cfg.should_auto_close_pair(open_str, char_after, &scope) {
                        resolved = Some(close_s.to_string());
                    } else {
                        all_allowed = false;
                        break;
                    }
                }
                if all_allowed {
                    resolved
                } else {
                    None
                }
            } else {
                match ch {
                    '(' => Some(")".to_string()),
                    '[' => Some("]".to_string()),
                    '{' => Some("}".to_string()),
                    '"' => Some("\"".to_string()),
                    '\'' => Some("'".to_string()),
                    _ => None,
                }
            };
            if let Some(close_str) = pair_close {
                let open_len = ch.len_utf8();
                let close_len = close_str.len();
                let pair_str = format!("{ch}{close_str}");
                let mut cursor_offs: Vec<(usize, usize)> = {
                    let buf = self.buffer.read();
                    self.cursor_state
                        .selections
                        .iter()
                        .enumerate()
                        .map(|(idx, sel)| (idx, buf.position_to_offset(sel.active.line, sel.active.column)))
                        .collect()
                };
                cursor_offs.sort_by_key(|&(_, o)| o);
                let old_auto = self.auto_closed_offsets.clone();
                let entries: Vec<(usize, usize, usize, String, bool)> = cursor_offs
                    .iter()
                    .map(|&(idx, off)| (idx, off, off, pair_str.clone(), true))
                    .collect();
                if self.apply_cursor_edits(entries) {
                    // Position every cursor between its opener & closer, and track auto-closed offsets.
                    let mut new_auto = BTreeSet::new();
                    for &old_o in &old_auto {
                        let before_cnt = cursor_offs.iter().filter(|&&(_, o)| o <= old_o).count();
                        new_auto.insert(old_o + before_cnt * pair_str.len());
                    }
                    let new_sels: Vec<Selection> = {
                        let buf = self.buffer.read();
                        if self.cursor_state.selections.len() == 1 {
                            let p = self.primary_position();
                            let after_pair = buf.position_to_offset(p.line, p.column);
                            let closer_off = after_pair.saturating_sub(close_len);
                            new_auto.insert(closer_off);
                            let (l, c) = buf.offset_to_position(closer_off.min(buf.len()));
                            vec![Selection::cursor(Position::new(l, c))]
                        } else {
                            let mut by_idx: Vec<(usize, Selection)> =
                                Vec::with_capacity(cursor_offs.len());
                            for (rank, &(idx, off)) in cursor_offs.iter().enumerate() {
                                let closer_off = off + rank * pair_str.len() + open_len;
                                new_auto.insert(closer_off);
                                let (l, c) = buf.offset_to_position(closer_off.min(buf.len()));
                                by_idx.push((idx, Selection::cursor(Position::new(l, c))));
                            }
                            by_idx.sort_by_key(|(idx, _)| *idx);
                            by_idx.into_iter().map(|(_, s)| s).collect()
                        }
                    };
                    self.auto_closed_offsets = new_auto;
                    self.cursor_state.selections = new_sels;
                    self.cursor_state.normalize_and_merge();
                    self.maybe_trigger_format_on_type(ch);
                    return;
                }
            }
        }

        // 5. Regular single-char insertion (with Overtype mode & typing undo coalescing).
        let is_single_empty =
            self.cursor_state.selections.len() == 1 && self.cursor_state.primary().is_empty();
        if is_single_empty {
            let pos = self.primary_position();
            let (off, replace_end) = {
                let buf = self.buffer.read();
                let o = buf.position_to_offset(pos.line, pos.column);
                let end = if self.overtype_mode && o < buf.len() {
                    let b = buf.get_byte(o);
                    if matches!(b, Some(b'\n' | b'\r')) {
                        o
                    } else {
                        buf.next_grapheme_boundary(o)
                    }
                } else {
                    o
                };
                (o, end)
            };
            let delta = s.len() as isize - (replace_end - off) as isize;
            let shifted: BTreeSet<usize> = self
                .auto_closed_offsets
                .iter()
                .filter_map(|&o| {
                    if o >= off {
                        usize::try_from(o as isize + delta).ok()
                    } else {
                        Some(o)
                    }
                })
                .collect();
            self.preferred_visual_col = None;
            self.auto_closed_offsets.clear();
            let typing_kind = if replace_end == off {
                Some(TypingEditKind::Insert)
            } else {
                None
            };
            self.apply_cursor_edits_with_typing_kind(
                vec![(0, off, replace_end, s.to_string(), true)],
                typing_kind,
            );
            self.auto_closed_offsets = shifted;
        } else {
            if self.overtype_mode {
                let entries: Vec<(usize, usize, usize, String, bool)> = {
                    let buf = self.buffer.read();
                    self.cursor_state
                        .selections
                        .iter()
                        .enumerate()
                        .map(|(idx, sel)| {
                            let sp = sel.start();
                            let ep = sel.end();
                            let so = buf.position_to_offset(sp.line, sp.column);
                            let mut eo = buf.position_to_offset(ep.line, ep.column);
                            if eo == so
                                && so < buf.len()
                                && !matches!(buf.get_byte(so), Some(b'\n' | b'\r'))
                            {
                                eo = buf.next_grapheme_boundary(so);
                            }
                            (idx, so.min(eo), so.max(eo), s.to_string(), true)
                        })
                        .collect()
                };
                self.apply_cursor_edits(entries);
            } else {
                self.insert_text(s);
            }
        }
        if ch == '>' {
            self.maybe_auto_close_html_tag();
        }
        self.maybe_trigger_format_on_type(ch);
    }

    /// `html.autoClosingTags` (on by default in VS Code): typing the `>` of an opening tag such
    /// as `<p>` inserts `</p>` after the cursor. Void elements, self-closing tags, closing tags
    /// and `<!...>` are left alone, and so is a tag already followed by its closing tag.
    fn maybe_auto_close_html_tag(&mut self) {
        if !matches!(
            self.language_id.as_deref(),
            Some("html" | "handlebars" | "razor" | "vue-html" | "php")
        ) || self.cursor_state.selections.len() != 1
        {
            return;
        }
        let pos = self.primary_position();
        let (before, after) = {
            let buf = self.buffer.read();
            let Some(line) = buf.get_line_content(pos.line) else {
                return;
            };
            let cut = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
            (line[..cut].to_string(), line[cut..].to_string())
        };
        let Some(tag) = html_tag_to_auto_close(&before) else {
            return;
        };
        let closing = format!("</{tag}>");
        if after.starts_with(&closing) {
            return;
        }
        self.insert_text(&closing);
        self.set_primary_position(pos);
    }

    /// Find matching bracket pair `(cursor_bracket_pos, partner_pos)` when cursor is adjacent
    /// to `(`, `)`, `[`, `]`, `{`, `}`, skipping brackets inside strings and comments.
    ///
    /// Uses direct O(log n) `PieceTable` byte queries and bounded line-by-line scanning
    /// (zero full-buffer `to_string()` materialization on every frame).
    pub fn matching_bracket_pair(&self) -> Option<(Position, Position)> {
        const MAX_SCAN_LINES: usize = 5_000;
        const MAX_SCAN_BYTES: usize = 512 * 1024;
        const CONTEXT_PREFIX_LINES: usize = 128;

        let buf = self.buffer.read();
        let total_len = buf.len();
        if total_len == 0 {
            return None;
        }
        let pos = self.primary_position();
        let off = buf.position_to_offset(pos.line, pos.column).min(total_len);
        let is_bracket = |b: u8| matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}');

        // O(log n) fast exit when cursor is not adjacent to any bracket byte.
        let byte_at = if off < total_len { buf.get_byte(off) } else { None };
        let byte_before = if off > 0 { buf.get_byte(off - 1) } else { None };
        let (bracket_off, ch) = match (byte_at, byte_before) {
            (Some(b), _) if is_bracket(b) => (off, b),
            (_, Some(b)) if is_bracket(b) => (off - 1, b),
            _ => return None,
        };

        // Respect `editor.maxTokenizationLineLength` on overlong lines.
        let (bracket_line, _) = buf.offset_to_position(bracket_off);
        if buf
            .line_len_bytes(bracket_line)
            .is_some_and(|len| len > self.max_tokenization_line_length)
        {
            return None;
        }

        if !matches!(ch, b'(' | b'[' | b'{' | b')' | b']' | b'}') {
            return None;
        }

        let lang = self
            .detected_language_id()
            .unwrap_or_else(|| "rust".to_string());
        let line_count = buf.line_count();
        let is_large = total_len >= self.large_file_byte_threshold
            || line_count >= self.large_file_line_threshold;
        let max_lines = if is_large { 512 } else { MAX_SCAN_LINES };

        let (line_start_off, _) = buf.get_line_offsets(bracket_line)?;
        let bracket_rel = bracket_off.saturating_sub(line_start_off);

        // Compute initial multi-line comment/raw-string state by scanning a bounded prefix window.
        let prefix_start = bracket_line.saturating_sub(CONTEXT_PREFIX_LINES);
        let mut state = BracketScanState::default();
        for l in prefix_start..bracket_line {
            if buf
                .line_len_bytes(l)
                .is_some_and(|len| len > self.max_tokenization_line_length)
            {
                state.reset_on_long_line();
                continue;
            }
            if let Some(line_str) = buf.get_line_content(l) {
                scan_line_code_brackets(&line_str, &lang, &mut state, None);
            }
        }

        // Verify the bracket at cursor is actually in code (not string/comment).
        let cur_line_str = buf.get_line_content(bracket_line)?;
        let mut cur_line_brackets = Vec::new();
        let mut state_after_cur = state;
        scan_line_code_brackets(
            &cur_line_str,
            &lang,
            &mut state_after_cur,
            Some(&mut cur_line_brackets),
        );

        let cur_is_code = cur_line_brackets
            .iter()
            .any(|&(rel, b)| rel == bracket_rel && b == ch);
        if !cur_is_code {
            // If byte_at was inside a string/comment, fall back to checking byte_before.
            if bracket_off == off {
                if let Some(b_prev) = byte_before.filter(|&b| is_bracket(b)) {
                    let prev_off = off - 1;
                    let (prev_line, _) = buf.offset_to_position(prev_off);
                    if prev_line == bracket_line {
                        let prev_rel = prev_off.saturating_sub(line_start_off);
                        if cur_line_brackets
                            .iter()
                            .any(|&(rel, b)| rel == prev_rel && b == b_prev)
                        {
                            return self.find_matching_bracket_from(
                                &buf,
                                prev_line,
                                prev_rel,
                                b_prev,
                                &lang,
                                max_lines,
                                MAX_SCAN_BYTES,
                                state,
                                &cur_line_brackets,
                                state_after_cur,
                            );
                        }
                    }
                }
            }
            return None;
        }

        self.find_matching_bracket_from(
            &buf,
            bracket_line,
            bracket_rel,
            ch,
            &lang,
            max_lines,
            MAX_SCAN_BYTES,
            state,
            &cur_line_brackets,
            state_after_cur,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn find_matching_bracket_from(
        &self,
        buf: &PieceTable,
        bracket_line: usize,
        bracket_rel: usize,
        ch: u8,
        lang: &str,
        max_lines: usize,
        max_bytes: usize,
        _state_before_cur: BracketScanState,
        cur_line_brackets: &[(usize, u8)],
        state_after_cur: BracketScanState,
    ) -> Option<(Position, Position)> {
        let (partner, forward) = match ch {
            b'(' => (b')', true),
            b'[' => (b']', true),
            b'{' => (b'}', true),
            b')' => (b'(', false),
            b']' => (b'[', false),
            b'}' => (b'{', false),
            _ => return None,
        };

        let cur_line_content = buf.get_line_content(bracket_line)?;
        let start_col = byte_offset_to_utf16_col(&cur_line_content, bracket_rel);
        let start_pos = Position::new(bracket_line, start_col);
        let line_count = buf.line_count();

        if forward {
            let mut depth = 0usize;
            for &(rel, b) in cur_line_brackets {
                if rel < bracket_rel {
                    continue;
                }
                if b == ch {
                    depth += 1;
                } else if b == partner {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let col = byte_offset_to_utf16_col(&cur_line_content, rel);
                        return Some((start_pos, Position::new(bracket_line, col)));
                    }
                }
            }

            let mut state = state_after_cur;
            let mut scanned_bytes = cur_line_content.len();
            let last_line = bracket_line
                .saturating_add(max_lines)
                .min(line_count.saturating_sub(1));
            let mut line_brackets = Vec::new();
            for l in (bracket_line + 1)..=last_line {
                if scanned_bytes >= max_bytes {
                    break;
                }
                let Some(line_len) = buf.line_len_bytes(l) else {
                    break;
                };
                if line_len > self.max_tokenization_line_length {
                    state.reset_on_long_line();
                    continue;
                }
                let Some(line_str) = buf.get_line_content(l) else {
                    break;
                };
                scanned_bytes += line_str.len() + 1;
                line_brackets.clear();
                scan_line_code_brackets(&line_str, lang, &mut state, Some(&mut line_brackets));
                for &(rel, b) in &line_brackets {
                    if b == ch {
                        depth += 1;
                    } else if b == partner {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            let col = byte_offset_to_utf16_col(&line_str, rel);
                            return Some((start_pos, Position::new(l, col)));
                        }
                    }
                }
            }
            None
        } else {
            let mut depth = 0usize;
            for &(rel, b) in cur_line_brackets.iter().rev() {
                if rel > bracket_rel {
                    continue;
                }
                if b == ch {
                    depth += 1;
                } else if b == partner {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let col = byte_offset_to_utf16_col(&cur_line_content, rel);
                        return Some((start_pos, Position::new(bracket_line, col)));
                    }
                }
            }

            // Scan backward in bounded top-to-bottom chunks so multi-line comment state stays accurate.
            const BACKWARD_CHUNK: usize = 256;
            let min_line = bracket_line.saturating_sub(max_lines);
            let mut chunk_hi = bracket_line; // exclusive upper bound
            let mut scanned_bytes = cur_line_content.len();

            while chunk_hi > min_line && scanned_bytes < max_bytes {
                let chunk_lo = chunk_hi.saturating_sub(BACKWARD_CHUNK).max(min_line);
                let prefix_lo = chunk_lo.saturating_sub(64);
                let mut state = BracketScanState::default();
                for l in prefix_lo..chunk_lo {
                    if buf
                        .line_len_bytes(l)
                        .is_some_and(|len| len > self.max_tokenization_line_length)
                    {
                        state.reset_on_long_line();
                        continue;
                    }
                    if let Some(line_str) = buf.get_line_content(l) {
                        scan_line_code_brackets(&line_str, lang, &mut state, None);
                    }
                }

                type BracketLineChunk = (usize, String, Vec<(usize, u8)>);
                let mut chunk_lines: Vec<BracketLineChunk> =
                    Vec::with_capacity(chunk_hi - chunk_lo);
                for l in chunk_lo..chunk_hi {
                    if buf
                        .line_len_bytes(l)
                        .is_some_and(|len| len > self.max_tokenization_line_length)
                    {
                        state.reset_on_long_line();
                        continue;
                    }
                    if let Some(line_str) = buf.get_line_content(l) {
                        scanned_bytes += line_str.len() + 1;
                        let mut br = Vec::new();
                        scan_line_code_brackets(&line_str, lang, &mut state, Some(&mut br));
                        if !br.is_empty() {
                            chunk_lines.push((l, line_str, br));
                        }
                    }
                }

                for (l, line_str, br) in chunk_lines.into_iter().rev() {
                    for &(rel, b) in br.iter().rev() {
                        if b == ch {
                            depth += 1;
                        } else if b == partner {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                let col = byte_offset_to_utf16_col(&line_str, rel);
                                return Some((start_pos, Position::new(l, col)));
                            }
                        }
                    }
                }

                chunk_hi = chunk_lo;
            }
            None
        }
    }

    // --- Word, Line, Hit-Test & Scrollbar Helpers ---

    fn word_range_in_line(&self, line: &str, column: usize) -> (usize, usize) {
        if line.is_empty() {
            return (0, 0);
        }
        let byte_col = utf16_col_to_byte_offset(line, column).min(line.len());
        let probe_byte = if byte_col < line.len() {
            byte_col
        } else {
            line.grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
        };
        if let Some(cfg) = &self.language_config {
            if let Some((start_byte, end_byte)) = cfg.find_word_span_at(line, probe_byte) {
                let start_col = crate::model::byte_offset_to_utf16_col(line, start_byte);
                let end_col = crate::model::byte_offset_to_utf16_col(line, end_byte);
                if end_col > start_col {
                    return (start_col, end_col);
                }
            }
        }
        let classify = |s: &str| -> u8 {
            let c = s.chars().next().unwrap_or(' ');
            self.classify_word_char(c)
        };

        let graphemes: Vec<(usize, &str)> = line.grapheme_indices(true).collect();
        let Some(idx) = graphemes
            .iter()
            .position(|&(s, g)| probe_byte >= s && probe_byte < s + g.len())
        else {
            return (column, column);
        };
        let target_kind = classify(graphemes[idx].1);
        let mut start_idx = idx;
        while start_idx > 0 && classify(graphemes[start_idx - 1].1) == target_kind {
            start_idx -= 1;
        }
        let mut end_idx = idx;
        while end_idx + 1 < graphemes.len() && classify(graphemes[end_idx + 1].1) == target_kind {
            end_idx += 1;
        }
        let start_byte = graphemes[start_idx].0;
        let end_byte = graphemes[end_idx].0 + graphemes[end_idx].1.len();
        let start_col = crate::model::byte_offset_to_utf16_col(line, start_byte);
        let end_col = crate::model::byte_offset_to_utf16_col(line, end_byte);
        (start_col, end_col)
    }

    fn word_range_at(&self, pos: Position) -> (Position, Position) {
        let buf = self.buffer.read();
        let Some(line) = buf.get_line_content(pos.line) else {
            return (pos, pos);
        };
        let (start_col, end_col) = self.word_range_in_line(&line, pos.column);
        (
            Position::new(pos.line, start_col),
            Position::new(pos.line, end_col),
        )
    }

    fn whole_line_selection(&self, line: usize) -> Selection {
        let buf = self.buffer.read();
        let line_count = buf.line_count();
        let clamped = line.min(line_count.saturating_sub(1));
        if clamped + 1 < line_count {
            Selection::new(Position::new(clamped, 0), Position::new(clamped + 1, 0))
        } else {
            let end_col = buf
                .get_line_content(clamped)
                .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
            Selection::new(Position::new(clamped, 0), Position::new(clamped, end_col))
        }
    }

    /// Shared ViewZone-aware vertical hit-test mapping a viewport Y coordinate to its
    /// rendered [`WrapSegment`] (accounting for above-line CodeLens and inline PeekView ViewZones).
    fn visual_segment_at_y(
        &self,
        y: f32,
        bounds: Rect,
        font: &FontMetrics,
        buf: &PieceTable,
        max_wrap_cols: Option<usize>,
    ) -> (Option<WrapSegment>, f32) {
        let effective_lenses = self.effective_code_lenses();
        let codelens_zones = compute_codelens_view_zones(&effective_lenses, font);
        let peek_zone_h = if self.peek_view.is_visible {
            self.peek_view.view_zone_height(bounds, font)
        } else {
            0.0
        };
        let has_view_zones = !codelens_zones.is_empty() || peek_zone_h > 0.0;

        self.with_visual_layout(buf, max_wrap_cols, |visual| {
            let total = visual.total_rows();
            if total == 0 {
                return (None, 0.0);
            }
            let max_st = total.saturating_sub(1) as f32;
            let clamped_scroll_top = if self.scroll_top.is_finite() {
                self.scroll_top.clamp(0.0, max_st)
            } else {
                0.0
            };
            if !has_view_zones {
                let clicked_row = ((y - bounds.min_y()) / font.line_height + clamped_scroll_top)
                    .floor()
                    .max(0.0) as usize;
                let clamped_row = clicked_row.min(total - 1);
                return (visual.segment_at(clamped_row, buf), clamped_scroll_top);
            }
            let start_row = (clamped_scroll_top.floor().clamp(0.0, usize::MAX as f32) as usize)
                .min(total - 1);
            let vis_rows = ((bounds.height() / font.line_height)
                .ceil()
                .clamp(0.0, (usize::MAX - 1) as f32) as usize)
                .saturating_add(4);
            let end_row = start_row.saturating_add(vis_rows).min(total);
            let segs = visual.segments_in_range(start_row, end_row, buf);
            let first_line = segs.first().map_or(0, |s| s.buffer_line);
            let scroll_base_y =
                self.view_zone_scroll_base_y(first_line, &codelens_zones, peek_zone_h);
            let mut best: Option<WrapSegment> = None;
            for seg in segs {
                let extra_y =
                    self.extra_view_zone_y_before_line(seg.buffer_line, &codelens_zones, peek_zone_h)
                        - scroll_base_y;
                let seg_y = bounds.min_y()
                    + (seg.visual_row as f32 - clamped_scroll_top) * font.line_height
                    + extra_y;
                if y < seg_y + font.line_height {
                    return (Some(seg), clamped_scroll_top);
                }
                best = Some(seg);
            }
            (best, clamped_scroll_top)
        })
    }

    fn point_to_buffer_pos(
        &self,
        pt: Point,
        bounds: Rect,
        gutter_w: f32,
        font: &FontMetrics,
        round: bool,
    ) -> Position {
        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, font);
        let eff_scroll_left = if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded) {
            0.0
        } else if self.scroll_left.is_finite() {
            self.scroll_left.max(0.0)
        } else {
            0.0
        };

        let buf = self.buffer.read();
        let (seg_opt, _) = self.visual_segment_at_y(pt.y, bounds, font, &buf, max_wrap_cols);
        let Some(seg) = seg_opt else {
            return Position::new(0, 0);
        };
        let (code_min_x, _) = self.code_horizontal_span(bounds, gutter_w);
        let text_area_x = code_min_x + 8.0;
        let char_w = if font.char_width.is_finite() && font.char_width > 0.0 {
            font.char_width
        } else {
            8.0
        };
        let rel_px = (pt.x - text_area_x)
            + eff_scroll_left * char_w
            - seg.wrapped_indent_cols as f32 * char_w;
        let line_content = buf.get_line_content(seg.buffer_line).unwrap_or_default();
        if seg.is_first_segment
            && seg.is_last_segment
            && !self.inlay_hints.is_empty()
            && self
                .inlay_hints
                .iter()
                .any(|h| h.position.line == seg.buffer_line && !h.label.is_empty())
        {
            let layout = InlayLineLayout::compute(
                seg.buffer_line,
                &line_content,
                &self.inlay_hints,
                font,
                self.tab_size,
            );
            let col = layout.x_to_utf16_col(&line_content, rel_px, font, self.tab_size);
            return Position::new(seg.buffer_line, col);
        }
        let seg_slice = line_content
            .get(seg.byte_start..seg.byte_end)
            .unwrap_or_default();
        let rel_utf16 = font.hit_test_line_utf16(seg_slice, rel_px, self.tab_size, round);
        Position::new(seg.buffer_line, seg.utf16_start + rel_utf16)
    }

    pub fn vertical_scrollbar_rect(&self, bounds: Rect, gutter_w: f32) -> Option<Rect> {
        if !bounds.is_finite_positive() || bounds.height() < 40.0 {
            return None;
        }
        let (code_min_x, code_max_x) = self.code_horizontal_span(bounds, gutter_w);
        if code_max_x - code_min_x < VERTICAL_SCROLLBAR_W + 20.0 {
            return None;
        }
        Some(Rect::from_xywh(
            bounds.max_x() - VERTICAL_SCROLLBAR_W,
            bounds.min_y(),
            VERTICAL_SCROLLBAR_W,
            bounds.height(),
        ))
    }

    pub fn horizontal_scrollbar_rect(
        &self,
        bounds: Rect,
        gutter_w: f32,
        font: &FontMetrics,
    ) -> Option<Rect> {
        self.horizontal_scrollbar_rect_with_max_scroll(bounds, gutter_w, font)
            .map(|(rect, _)| rect)
    }

    fn horizontal_scrollbar_rect_with_max_scroll(
        &self,
        bounds: Rect,
        gutter_w: f32,
        font: &FontMetrics,
    ) -> Option<(Rect, f32)> {
        const SCROLLBAR_H: f32 = 12.0;
        if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded)
            || !bounds.is_finite_positive()
            || !font.is_finite()
            || bounds.height() < 40.0
        {
            return None;
        }
        let max_sl = self.max_scroll_left(bounds, gutter_w, font);
        if max_sl <= 0.0 {
            return None;
        }
        let (track_x, code_right) = self.code_horizontal_span(bounds, gutter_w);
        let right_edge = self
            .vertical_scrollbar_rect(bounds, gutter_w)
            .map_or(code_right, |r| code_right.min(r.min_x()));
        let track_w = (right_edge - track_x).max(0.0);
        if track_w < 24.0 {
            return None;
        }
        Some((
            Rect::from_xywh(
                track_x,
                bounds.max_y() - SCROLLBAR_H,
                track_w,
                SCROLLBAR_H,
            ),
            max_sl,
        ))
    }

    fn cached_max_line_width(&self, buf: &PieceTable, font: &FontMetrics) -> f32 {
        let line_count = buf.line_count();
        if line_count == 0 {
            return 0.0;
        }
        let buf_revision = buf.revision();
        let buffer_epoch = self.buffer_layout_epoch.load(Ordering::Relaxed);
        let buf_len = buf.len();
        let tab_size = self.tab_size.max(1);
        let is_large = buf_len >= self.large_file_byte_threshold
            || line_count >= self.large_file_line_threshold;
        let large_window_bucket = if is_large {
            let start_l = if self.scroll_top.is_finite() {
                (self.scroll_top.max(0.0).floor() as usize).min(line_count.saturating_sub(1))
            } else {
                0
            };
            Some(start_l / 128)
        } else {
            None
        };

        let font_size_bits = font.font_size.to_bits();
        let char_width_bits = font.char_width.to_bits();
        let letter_spacing_bits = if font.letter_spacing.is_finite() {
            font.letter_spacing.to_bits()
        } else {
            0.0_f32.to_bits()
        };
        let is_fixed_grid = font.is_fixed_grid();

        {
            let cache = self.max_line_width_cache.lock();
            if let Some(entry) = cache.as_ref() {
                if entry.buf_revision == buf_revision
                    && entry.buffer_epoch == buffer_epoch
                    && entry.buf_len == buf_len
                    && entry.line_count == line_count
                    && entry.tab_size == tab_size
                    && entry.font_size_bits == font_size_bits
                    && entry.char_width_bits == char_width_bits
                    && entry.font_weight == font.font_weight
                    && entry.letter_spacing_bits == letter_spacing_bits
                    && entry.is_fixed_grid == is_fixed_grid
                    && entry.large_window_bucket == large_window_bucket
                    && entry.font_family == font.font_family
                    && entry.font_ligatures == font.font_ligatures
                {
                    return entry.max_width;
                }
            }
        }

        let (scan_start, scan_end) = if let Some(bucket) = large_window_bucket {
            let start = (bucket * 128).min(line_count.saturating_sub(1));
            let end = start.saturating_add(256).min(line_count);
            (start, end)
        } else {
            (0, line_count.min(2000))
        };

        let mut max_w = 0.0_f32;
        if scan_end.saturating_sub(scan_start) <= 16 {
            for l in scan_start..scan_end {
                if let Some(line) = buf.get_line_content(l) {
                    let w = bounded_line_width(font, &line, tab_size);
                    if w > max_w {
                        max_w = w;
                    }
                }
            }
        } else {
            // Shortlist at most 8 widest candidate lines using zero-shaping pure-Rust width
            // estimation (top 4 by visual columns + top 4 by proportional-weighted width) so
            // computing max_scroll_left never thrashes the desktop text-shaping cache.
            const TOP_K: usize = 4;
            let mut top_cols: Vec<(usize, usize, String)> = Vec::with_capacity(TOP_K + 1);
            let mut top_weighted: Vec<(usize, usize, String)> = Vec::with_capacity(TOP_K + 1);
            let mut min_cols = 0usize;
            let mut min_weighted = 0usize;

            let mut line_buf = String::new();
            for l in scan_start..scan_end {
                if !buf.copy_line_content_into(l, &mut line_buf) || line_buf.is_empty() {
                    continue;
                }
                let (cols, weighted) = estimate_line_width_candidates(&line_buf, tab_size);
                if top_cols.len() < TOP_K || cols > min_cols {
                    top_cols.push((cols, l, line_buf.clone()));
                    top_cols.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
                    top_cols.truncate(TOP_K);
                    min_cols = top_cols.last().map_or(0, |x| x.0);
                }
                if top_weighted.len() < TOP_K || weighted > min_weighted {
                    top_weighted.push((weighted, l, line_buf.clone()));
                    top_weighted.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
                    top_weighted.truncate(TOP_K);
                    min_weighted = top_weighted.last().map_or(0, |x| x.0);
                }
            }

            let mut measured_lines: Vec<usize> = Vec::with_capacity(TOP_K * 2);
            for (_, l, line) in top_cols.into_iter().chain(top_weighted) {
                if measured_lines.contains(&l) {
                    continue;
                }
                measured_lines.push(l);
                let w = bounded_line_width(font, &line, tab_size);
                if w > max_w {
                    max_w = w;
                }
            }
        }

        *self.max_line_width_cache.lock() = Some(CachedMaxLineWidth {
            buf_revision,
            buffer_epoch,
            buf_len,
            line_count,
            tab_size,
            font_family: font.font_family.clone(),
            font_size_bits,
            char_width_bits,
            font_weight: font.font_weight,
            letter_spacing_bits,
            font_ligatures: font.font_ligatures.clone(),
            is_fixed_grid,
            large_window_bucket,
            max_width: max_w,
        });
        max_w
    }

    fn max_scroll_left(&self, bounds: Rect, gutter_w: f32, font: &FontMetrics) -> f32 {
        if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded) {
            return 0.0;
        }
        let char_w = if font.char_width.is_finite() && font.char_width > 0.0 {
            font.char_width
        } else {
            return 0.0;
        };
        let (code_min_x, code_right) = self.code_horizontal_span(bounds, gutter_w);
        let text_area_x = code_min_x + 8.0;
        let visible_cols = ((code_right - text_area_x).max(0.0) / char_w).floor();
        let buf = self.buffer.read();
        let max_w = self.cached_max_line_width(&buf, font);
        ((max_w / char_w + 4.0) - visible_cols).max(0.0)
    }

    /// Scroll editor viewport horizontally (`delta_x`, or `Shift+Wheel` via `delta_y`) and
    /// vertically (`delta_y`), honoring word-wrap horizontal scroll constraints and smooth scrolling.
    pub fn handle_scroll_xy(
        &mut self,
        delta_x: f32,
        delta_y: f32,
        shift_held: bool,
        bounds: Rect,
    ) {
        let font = self
            .last_render_bounds
            .lock()
            .as_ref()
            .map(|(_, f)| f.clone())
            .unwrap_or_else(FontMetrics::default_monospace);
        self.handle_scroll_xy_with_font(delta_x, delta_y, shift_held, bounds, &font);
    }

    fn handle_scroll_xy_with_font(
        &mut self,
        delta_x: f32,
        delta_y: f32,
        shift_held: bool,
        bounds: Rect,
        font: &FontMetrics,
    ) {
        let gutter_w = self.gutter_width(font);
        let safe_dx = if delta_x.is_finite() { delta_x } else { 0.0 };
        let safe_dy = if delta_y.is_finite() { delta_y } else { 0.0 };
        // VS Code / desktop convention: Shift+Wheel scrolls horizontally when delta_x is 0.
        let (eff_dx, eff_dy) = if shift_held && safe_dx.abs() <= f32::EPSILON && safe_dy != 0.0 {
            (safe_dy, 0.0)
        } else {
            (safe_dx, safe_dy)
        };

        if eff_dy != 0.0 {
            let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, font);
            let total_rows = {
                let buf = self.buffer.read();
                self.with_visual_layout(&buf, max_wrap_cols, |v| v.total_rows())
            };
            let max_st = total_rows.saturating_sub(1) as f32;
            let safe_scroll_top = if self.scroll_top.is_finite() {
                self.scroll_top.clamp(0.0, max_st)
            } else {
                0.0
            };
            self.scroll_top = safe_scroll_top;
            let base = match self.scroll_target {
                Some(target) if self.smooth_scrolling => target,
                _ => safe_scroll_top,
            };
            let raw = base - eff_dy / font.line_height.max(1.0);
            let next = if raw.is_nan() {
                0.0
            } else {
                raw.clamp(0.0, max_st)
            };
            if self.smooth_scrolling {
                self.scroll_target = Some(next);
            } else {
                self.scroll_target = None;
                self.scroll_top = next;
            }
        }

        if eff_dx != 0.0 && !matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded) {
            let max_sl = self.max_scroll_left(bounds, gutter_w, font);
            let safe_scroll_left = if self.scroll_left.is_finite() {
                self.scroll_left.clamp(0.0, max_sl)
            } else {
                0.0
            };
            let char_w = if font.char_width.is_finite() && font.char_width > 0.0 {
                font.char_width
            } else {
                8.0
            };
            let raw_x = safe_scroll_left - eff_dx / char_w;
            self.scroll_left = if raw_x.is_nan() {
                0.0
            } else {
                raw_x.clamp(0.0, max_sl)
            };
        }
    }

    fn vertical_thumb_rect(&self, track: Rect, total_rows: usize, font: &FontMetrics) -> Rect {
        let max_scroll = total_rows.saturating_sub(1) as f32;
        let vis_rows = (track.height() / font.line_height.max(1.0)).max(1.0);
        // The last line can scroll to the top (`editor.scrollBeyondLastLine`).
        let thumb_h = ((vis_rows / (max_scroll + vis_rows)) * track.height())
            .clamp(20.0_f32.min(track.height()), track.height());
        let travel = (track.height() - thumb_h).max(0.0);
        let ratio = if max_scroll > 0.0 {
            (self.scroll_top.clamp(0.0, max_scroll) / max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Rect::from_xywh(
            track.min_x() + 2.0,
            track.min_y() + ratio * travel,
            (track.width() - 4.0).max(2.0),
            thumb_h,
        )
    }

    fn horizontal_thumb_rect(
        &self,
        track: Rect,
        max_scroll_left: f32,
        visible_cols: f32,
    ) -> Rect {
        let total_cols = (visible_cols + max_scroll_left).max(1.0);
        let thumb_w = ((visible_cols / total_cols) * track.width())
            .clamp(20.0_f32.min(track.width()), track.width());
        let travel = (track.width() - thumb_w).max(0.0);
        let ratio = if max_scroll_left > 0.0 {
            (self.scroll_left.clamp(0.0, max_scroll_left) / max_scroll_left).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Rect::from_xywh(
            track.min_x() + ratio * travel,
            track.min_y() + 2.0,
            thumb_w,
            (track.height() - 4.0).max(2.0),
        )
    }

    fn execute_context_menu_action(&mut self, action: ContextMenuAction) {
        match action {
            ContextMenuAction::Cut => {
                self.cut();
            }
            ContextMenuAction::Copy => {
                self.copy();
            }
            ContextMenuAction::Paste => {
                self.paste();
            }
            ContextMenuAction::ToggleComment => {
                self.toggle_line_comment();
            }
            ContextMenuAction::SelectAll => {
                let buf = self.buffer.read();
                let last_line = buf.line_count().saturating_sub(1);
                let last_col = buf
                    .get_line_content(last_line)
                    .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                drop(buf);
                self.cursor_state.clear_secondary_cursors();
                self.cursor_state.primary_mut().anchor = Position::new(0, 0);
                self.cursor_state.primary_mut().active = Position::new(last_line, last_col);
            }
            ContextMenuAction::GoToDefinition => {
                self.last_action = Some(EditorAction::GoToDefinition(self.primary_position()));
            }
            ContextMenuAction::FormatDocument => {
                self.last_action = Some(EditorAction::FormatDocument);
            }
            ContextMenuAction::CommandPalette => {
                self.last_action = Some(EditorAction::OpenCommandPalette);
            }
        }
    }
}

impl View for EditorView {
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
        *self.last_render_bounds.lock() = Some((bounds, font.clone()));

        let matching_brackets = if self.is_focused {
            self.matching_bracket_pair()
        } else {
            None
        };

        let buf = self.buffer.read();
        let line_count = buf.line_count();
        let gutter_w = self.gutter_width(font);
        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, font);
        let (total_rows, scroll_top, segments, buf_scroll_top_for_mm) =
            self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                let total_rows = visual.total_rows().max(1);
                let max_scroll_top = total_rows.saturating_sub(1) as f32;
                let scroll_top = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll_top)
                } else {
                    0.0
                };
                let start_row = (scroll_top.floor().clamp(0.0, usize::MAX as f32) as usize)
                    .min(total_rows.saturating_sub(1));
                let visible_rows = ((bounds.height() / font.line_height)
                    .ceil()
                    .clamp(0.0, (usize::MAX - 1) as f32) as usize)
                    .saturating_add(1);
                let end_row = start_row.saturating_add(visible_rows).min(total_rows);
                let segments = visual.segments_in_range(start_row, end_row, &buf);
                let buf_scroll_top = visual.visual_scroll_to_buffer_scroll(scroll_top);
                (total_rows, scroll_top, segments, buf_scroll_top)
            });

        let raw_scroll_left = if self.scroll_left.is_finite() {
            self.scroll_left.clamp(0.0, MAX_SCROLL_LEFT_COLS)
        } else {
            0.0
        };
        let scroll_left = if matches!(self.word_wrap, WordWrapMode::On | WordWrapMode::Bounded) {
            0.0
        } else {
            raw_scroll_left
        };

        // 1. Editor background
        scene.push_finite_quad(
            Quad::new(bounds).with_background(theme.editor_background),
        );

        // 2. Gutter background (VS Code draws no line between the gutter and the code)
        let gutter_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), gutter_w, bounds.height());
        *self.last_gutter_w.lock() = gutter_w;
        scene.push_finite_quad(
            Quad::new(gutter_rect)
                .with_background(theme.editor_gutter_background),
        );

        // 3. Minimap / clip geometry and ViewZones (above-line CodeLens + inline PeekView)
        let mm_rect = self.minimap_rect_with_gutter(bounds, gutter_w);
        let (code_min_x, code_max_x) = self.code_horizontal_span(bounds, gutter_w);
        if !code_min_x.is_finite() || !code_max_x.is_finite() {
            return;
        }
        let mut code_area_w = (code_max_x - code_min_x).max(0.0);
        if !code_area_w.is_finite() {
            return;
        }
        if let Some(mm) = mm_rect {
            if self.minimap_state.side == MinimapSide::Right {
                while code_min_x + code_area_w > mm.min_x() && code_area_w > 0.0 {
                    code_area_w = f32::from_bits(code_area_w.to_bits() - 1);
                }
            }
        }
        let code_clip_rect = Rect::from_xywh(
            code_min_x,
            bounds.min_y(),
            code_area_w,
            bounds.height(),
        );
        if !code_clip_rect.is_finite() {
            return;
        }

        let effective_lenses = self.effective_code_lenses();
        let codelens_zones = compute_codelens_view_zones(&effective_lenses, font);
        let peek_zone_h = if self.peek_view.is_visible {
            self.peek_view.view_zone_height(bounds, font)
        } else {
            0.0
        };
        let first_visible_line = segments.first().map_or(0, |s| s.buffer_line);
        let scroll_base_y =
            self.view_zone_scroll_base_y(first_visible_line, &codelens_zones, peek_zone_h);
        let row_y_for_seg = |seg: &WrapSegment| -> f32 {
            let extra =
                self.extra_view_zone_y_before_line(seg.buffer_line, &codelens_zones, peek_zone_h)
                    - scroll_base_y;
            bounds.min_y() + (seg.visual_row as f32 - scroll_top) * font.line_height + extra
        };

        let primary_pos = self.primary_position();
        let text_area_x = code_min_x + 8.0;

        // Warm up tokenizer cache safely: bounded to local window on large files to stay O(viewport),
        // skipping lines exceeding `editor.maxTokenizationLineLength`.
        let is_large_doc = buf.len() >= self.large_file_byte_threshold
            || line_count >= self.large_file_line_threshold;
        let max_tok_len = self.max_tokenization_line_length;
        let max_warmup_line = segments
            .last()
            .map_or(0, |s| (s.buffer_line + 1).min(line_count));
        {
            let mut highlighter_guard = self.syntax_highlighter.lock();
            if let Some(highlighter) = highlighter_guard.as_mut() {
                if highlighter.requires_sequential_warmup() || line_count <= 512 {
                    if !is_large_doc && max_warmup_line <= 4096 {
                        let last_cached = highlighter.cache_len();
                        if last_cached < max_warmup_line {
                            for l in last_cached..max_warmup_line {
                                if buf.line_len_bytes(l).is_some_and(|len| len <= max_tok_len) {
                                    if let Some(content) = buf.get_line_content(l) {
                                        highlighter.get_line_tokens(l, &content);
                                    }
                                }
                            }
                        }
                    } else if !segments.is_empty() {
                        let win_start = segments[0].buffer_line.saturating_sub(64);
                        for l in win_start..max_warmup_line {
                            if buf.line_len_bytes(l).is_some_and(|len| len <= max_tok_len) {
                                if let Some(content) = buf.get_line_content(l) {
                                    highlighter.get_line_tokens(l, &content);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Measure ASCII digit widths once per frame (10 cached single-char lookups instead of
        // shaping thousands of distinct multi-digit gutter line numbers on scroll).
        let gutter_digit_widths: Option<[f32; 10]> = if self.line_numbers != LineNumbersMode::Off {
            const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
            let mut w = [font.char_width; 10];
            for (i, d) in DIGITS.iter().enumerate() {
                let mw = font.text_width(d);
                if mw.is_finite() && mw > 0.0 {
                    w[i] = mw;
                }
            }
            Some(w)
        } else {
            None
        };

        // 4. Gutter pass (breakpoints, execution arrow, line numbers, fold chevrons)
        for seg in &segments {
            if !seg.is_first_segment {
                continue;
            }
            let line_idx = seg.buffer_line;
            let line_y = row_y_for_seg(seg);
            if !line_y.is_finite() || !(line_y + font.line_height).is_finite() {
                continue;
            }
            let line_1based = line_idx + 1;

            // Breakpoint dot in gutter margin
            if self.breakpoints.contains(&line_1based) {
                let dot_size = 10.0;
                let dot_x = bounds.min_x() + 4.0;
                let dot_y = line_y + (font.line_height - dot_size) / 2.0;
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(dot_x, dot_y, dot_size, dot_size))
                        .with_background(theme.interactive.debug_icon_breakpoint_fg)
                        .with_corner_radius(dot_size / 2.0),
                );
            }

            // Execution arrow in gutter
            if self.execution_line == Some(line_1based) {
                let arrow_x = bounds.min_x() + 4.0;
                scene.push_finite_text(
                    GlyphRun::new(
                        "▶".to_string(),
                        Point::new(arrow_x, line_y),
                        Rect::from_xywh(arrow_x, line_y, 12.0, font.line_height),
                        Rgba::new(1.0, 0.85, 0.2, 1.0),
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }

            // Comment thread gutter badge indicator on anchored lines
            if !self.comment_threads.is_empty() {
                let mut anchored = 0usize;
                let mut total_comments = 0usize;
                for thread in &self.comment_threads {
                    if thread.line == line_idx {
                        anchored += 1;
                        total_comments += thread.comment_count.max(1);
                    }
                }
                if anchored > 0 {
                    let badge_size = 12.0_f32.min(font.line_height.max(8.0));
                    let badge_x = bounds.min_x()
                        + if self.breakpoints.contains(&line_1based) {
                            15.0
                        } else {
                            4.0
                        };
                    let badge_y = line_y + (font.line_height - badge_size) * 0.5;
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(badge_x, badge_y, badge_size, badge_size))
                            .with_background(theme.editor_info_foreground)
                            .with_corner_radius(3.0),
                    );
                    let badge_label = total_comments.to_string();
                    let label_size = (font.font_size * 0.72).max(8.0);
                    let lw = font.text_width_sized(&badge_label, label_size);
                    let lx = badge_x + ((badge_size - lw) * 0.5).max(1.0);
                    scene.push_finite_text(
                        GlyphRun::new(
                            badge_label,
                            Point::new(lx, badge_y),
                            Rect::from_xywh(lx, badge_y, lw.max(4.0), badge_size),
                            Rgba::white(),
                            label_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }

            // Gutter line number (`editor.lineNumbers`: on / relative / interval / off)
            let line_num_opt = match self.line_numbers {
                LineNumbersMode::Off => None,
                LineNumbersMode::On => Some(line_1based.to_string()),
                LineNumbersMode::Relative => {
                    if line_idx == primary_pos.line {
                        Some(line_1based.to_string())
                    } else {
                        Some(line_idx.abs_diff(primary_pos.line).to_string())
                    }
                }
                LineNumbersMode::Interval => {
                    if line_idx == primary_pos.line || line_1based % 10 == 0 {
                        Some(line_1based.to_string())
                    } else {
                        None
                    }
                }
            };
            if let Some(line_num_str) = line_num_opt {
                let num_w = if let Some(dw) = gutter_digit_widths {
                    line_num_str
                        .bytes()
                        .map(|b| {
                            if b.is_ascii_digit() {
                                dw[(b - b'0') as usize]
                            } else {
                                font.char_width
                            }
                        })
                        .sum()
                } else {
                    font.text_width(&line_num_str)
                };
                let num_x = bounds.min_x() + gutter_w - 16.0 - num_w - 2.0;
                let num_color = if line_idx == primary_pos.line {
                    theme.editor_line_number_active
                } else {
                    theme.editor_line_number
                };

                scene.push_finite_text(
                    GlyphRun::new(
                        line_num_str,
                        Point::new(num_x, line_y),
                        Rect::from_xywh(num_x, line_y, num_w, font.line_height),
                        num_color,
                        font.font_size,
                    )
                    .with_font_metrics(font),
                );
            }

            // Quick Fix lightbulb indicator in gutter
            if self.has_quick_fix_on_line(line_idx) {
                let is_preferred = self
                    .quick_fix_actions
                    .iter()
                    .any(|a| a.line == line_idx && a.is_preferred);
                let bulb_color = if is_preferred {
                    theme.editor_extra.lightbulb_autofix_fg
                } else {
                    theme.editor_extra.lightbulb_fg
                };
                let bulb_x = self.lightbulb_x(bounds, gutter_w, line_idx);
                scene.push_finite_text(
                    GlyphRun::new(
                        "💡".to_string(),
                        Point::new(bulb_x, line_y),
                        Rect::from_xywh(bulb_x, line_y, 14.0, font.line_height),
                        bulb_color,
                        (font.font_size * 0.85).max(8.0),
                    )
                    .with_font_metrics(font),
                );
            }

            // Gutter fold chevron indicator in [min_x + gutter_w - 16.0, min_x + gutter_w)
            let is_collapsed = self.folding_model.is_collapsed(line_idx);
            let show_fold_control = match self.folding_controls {
                FoldingControls::Always => true,
                FoldingControls::Never => false,
                FoldingControls::Mouseover => is_collapsed || self.gutter_hovered,
            };
            if show_fold_control && self.folding_model.is_foldable(line_idx) {
                let icon = if is_collapsed {
                    "$(chevron-right)"
                } else {
                    "$(chevron-down)"
                };
                let fold_x = bounds.min_x() + gutter_w - 15.0;
                let _ = rustcode_platform::render::push_label_glyph_runs(
                    scene,
                    icon,
                    Point::new(fold_x, line_y),
                    Rect::from_xywh(fold_x, line_y, 14.0, font.line_height),
                    font,
                    font.font_size.min(14.0),
                    theme.editor_extra.gutter_folding_control_fg,
                    false,
                    false,
                    false,
                );
            }

            // Git gutter diff bar (Added / Modified / Deleted) from `git_diff_lines` or `DecorationModel`
            let git_change = self.git_diff_lines.get(&line_idx).copied().or_else(|| {
                self.decoration_model
                    .for_line(line_idx)
                    .into_iter()
                    .find_map(|d| match d.kind {
                        DecorationKind::GitAdded => Some(GitGutterChangeKind::Added),
                        DecorationKind::GitModified => Some(GitGutterChangeKind::Modified),
                        DecorationKind::GitDeleted => Some(GitGutterChangeKind::Deleted),
                        _ => None,
                    })
            });
            if let Some(kind) = git_change {
                let bar_x = bounds.min_x() + gutter_w - 3.5;
                match kind {
                    GitGutterChangeKind::Added => {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(bar_x, line_y, 3.0, font.line_height))
                                .with_background(theme.editor_extra.gutter_added_bg),
                        );
                    }
                    GitGutterChangeKind::Modified => {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(bar_x, line_y, 3.0, font.line_height))
                                .with_background(theme.editor_extra.gutter_modified_bg),
                        );
                    }
                    GitGutterChangeKind::Deleted => {
                        let notch_y = (line_y + font.line_height - 4.0).max(line_y);
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(bar_x - 1.0, notch_y, 4.0, 4.0))
                                .with_background(theme.editor_extra.gutter_deleted_bg),
                        );
                    }
                }
            }
        }

        // 5. Clipped code area pass (rulers, current line highlight, indent guides, occurrences,
        // execution highlight, selections, text, whitespace/control chars, squigglies, cursors)
        scene.push_clip(code_clip_rect);

        // 5a0. Vertical column rulers (`editor.rulers`)
        if !self.rulers.is_empty() && font.char_width.is_finite() && font.char_width > 0.0 {
            for &col in self.rulers.iter().take(16) {
                if col == 0 {
                    continue;
                }
                let rx = text_area_x + (col as f32 - scroll_left) * font.char_width;
                if rx.is_finite() && rx >= code_clip_rect.min_x() && rx <= code_clip_rect.max_x() {
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(rx, bounds.min_y(), 1.0, bounds.height()))
                            .with_background(theme.editor_extra.ruler_fg),
                    );
                }
            }
        }

        // Precompute visible indentation levels & active indent guide scope (O(viewport)).
        let tab_sz = self.tab_size.max(1);
        let mut visible_indent_cols: HashMap<usize, usize> = HashMap::new();
        let mut active_indent_scope: Option<(usize, usize, usize)> = None;
        if self.render_indent_guides && !segments.is_empty() {
            let line_indent = |l: usize| -> Option<usize> {
                buf.get_line_content(l)
                    .and_then(|s| line_visual_indent_cols(&s, tab_sz))
            };
            let resolved_indent = |l: usize| -> usize {
                if let Some(cols) = line_indent(l) {
                    return cols;
                }
                let mut above = 0usize;
                for back in 1..=32 {
                    if let Some(prev) = l.checked_sub(back) {
                        if let Some(cols) = line_indent(prev) {
                            above = cols;
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let mut below = 0usize;
                for fwd in 1..=32 {
                    let next = l + fwd;
                    if next >= line_count {
                        break;
                    }
                    if let Some(cols) = line_indent(next) {
                        below = cols;
                        break;
                    }
                }
                above.min(below)
            };
            for seg in &segments {
                if seg.is_first_segment {
                    visible_indent_cols
                        .entry(seg.buffer_line)
                        .or_insert_with(|| resolved_indent(seg.buffer_line));
                }
            }
            if self.highlight_active_indent_guide && primary_pos.line < line_count {
                let cur_cols = *visible_indent_cols
                    .get(&primary_pos.line)
                    .unwrap_or(&resolved_indent(primary_pos.line));
                if cur_cols >= tab_sz {
                    let active_level = (cur_cols / tab_sz).saturating_sub(1);
                    let threshold = (active_level + 1) * tab_sz;
                    let mut scope_start = primary_pos.line;
                    let min_scan = primary_pos.line.saturating_sub(128);
                    while scope_start > min_scan && resolved_indent(scope_start - 1) >= threshold {
                        scope_start -= 1;
                    }
                    let mut scope_end = primary_pos.line;
                    let max_scan = (primary_pos.line + 128).min(line_count.saturating_sub(1));
                    while scope_end < max_scan && resolved_indent(scope_end + 1) >= threshold {
                        scope_end += 1;
                    }
                    active_indent_scope = Some((active_level, scope_start, scope_end));
                }
            }
        }

        // Precompute occurrence highlight target (selection or word under cursor, O(1) setup).
        let occurrence_target: Option<(String, bool, bool, Option<Selection>)> =
            if self.occurrences_highlight && !is_large_doc {
                let primary_sel = self.cursor_state.primary();
                if !primary_sel.is_empty() {
                    let s = primary_sel.start();
                    let e = primary_sel.end();
                    if s.line == e.line {
                        buf.get_line_content(s.line).and_then(|lc| {
                            let bs = utf16_col_to_byte_offset(&lc, s.column).min(lc.len());
                            let be = utf16_col_to_byte_offset(&lc, e.column).min(lc.len());
                            let slice = if bs < be && lc.is_char_boundary(bs) && lc.is_char_boundary(be) {
                                &lc[bs..be]
                            } else {
                                ""
                            };
                            if !slice.is_empty()
                                && slice.len() <= 128
                                && !slice.trim().is_empty()
                            {
                                Some((slice.to_string(), true, false, Some(primary_sel.clone())))
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    }
                } else if self.cursor_state.selections.len() == 1
                    && buf
                        .line_len_bytes(primary_pos.line)
                        .is_some_and(|len| len <= self.max_tokenization_line_length)
                {
                    let line_c = buf.get_line_content(primary_pos.line).unwrap_or_default();
                    let (ws, we) = self.word_range_in_line(&line_c, primary_pos.column);
                    if ws < we {
                        let bs = utf16_col_to_byte_offset(&line_c, ws).min(line_c.len());
                        let be = utf16_col_to_byte_offset(&line_c, we).min(line_c.len());
                        if bs < be && line_c.is_char_boundary(bs) && line_c.is_char_boundary(be) {
                            let word = &line_c[bs..be];
                            if word.len() <= 128
                                && word.chars().any(|c| c.is_alphanumeric() || c == '_')
                            {
                                Some((word.to_string(), false, true, None))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
        let mut occurrence_ruler_lines: Vec<usize> = Vec::new();

        // 5a. Current line highlight
        if self.is_focused {
            for seg in &segments {
                if seg.buffer_line == primary_pos.line {
                    let line_y = row_y_for_seg(seg);
                    if line_y.is_finite() && (line_y + font.line_height).is_finite() {
                        let hl_rect = Rect::from_xywh(
                            code_min_x,
                            line_y,
                            code_area_w,
                            font.line_height,
                        );
                        scene.push_finite_quad(
                            Quad::new(hl_rect).with_background(theme.editor_current_line),
                        );
                    }
                }
            }
        }

        // 5a'. Range highlight (Go to Line preview), drawn whether or not the editor has focus.
        if let Some((first, last)) = self.range_highlight {
            for seg in &segments {
                if seg.buffer_line >= first && seg.buffer_line <= last {
                    let line_y = row_y_for_seg(seg);
                    if line_y.is_finite() && (line_y + font.line_height).is_finite() {
                        let hl_rect =
                            Rect::from_xywh(code_min_x, line_y, code_area_w, font.line_height);
                        scene.push_finite_quad(
                            Quad::new(hl_rect)
                                .with_background(theme.editor_extra.range_highlight_bg),
                        );
                    }
                }
            }
        }

        let bracket_analysis = if (self.bracket_color_config.enabled
            || self.bracket_color_config.guides_enabled)
            && !segments.is_empty()
        {
            let first_l = segments[0].buffer_line;
            let last_l = segments.last().map_or(first_l, |s| s.buffer_line);
            let colorized_pairs = self.language_config.as_ref().map(|cfg| {
                BracketColorConfig::pairs_from_language_config(cfg.effective_colorized_bracket_pairs())
            });
            let themed_bracket_cfg = BracketColorConfig {
                enabled: self.bracket_color_config.enabled,
                guides_enabled: self.bracket_color_config.guides_enabled,
                palette: theme.editor_extra.bracket_foreground.to_vec(),
                unexpected_color: theme.editor_extra.bracket_unexpected_foreground,
                colorized_pairs,
            };
            let lang_for_brackets = self
                .detected_language_id()
                .unwrap_or_else(|| "rust".to_string());
            brackets::compute_visible_brackets_with_cursor(
                &buf,
                first_l,
                last_l,
                Some(primary_pos),
                &lang_for_brackets,
                &themed_bracket_cfg,
            )
        } else {
            BracketAnalysis::default()
        };
        let bracket_spans = &bracket_analysis.spans;
        let bracket_guides = &bracket_analysis.vertical_guides;
        let horizontal_bracket_guides = &bracket_analysis.horizontal_guides;
        let active_bracket_guide = &bracket_analysis.active_guide;

        let mut peek_anchor_bottom_y: Option<f32> = None;
        let selection_anchor_pos: Option<Position> = self.selection_anchor_offset.map(|off| {
            let safe = buf.align_crlf_start(buf.floor_char_boundary(off.min(buf.len())));
            let (line, col) = buf.offset_to_position(safe);
            Position::new(line, col)
        });

        for seg in &segments {
            let line_idx = seg.buffer_line;
            let line_y = row_y_for_seg(seg);
            if !line_y.is_finite() || !(line_y + font.line_height).is_finite() {
                continue;
            }
            if self.peek_view.is_visible && seg.is_last_segment && line_idx == self.peek_view.anchor_line {
                peek_anchor_bottom_y = Some(line_y + font.line_height);
            }
            let line_1based = line_idx + 1;

            // Current execution paused line highlight
            if self.execution_line == Some(line_1based) {
                let hl_rect = Rect::from_xywh(
                    code_min_x,
                    line_y,
                    code_area_w,
                    font.line_height,
                );
                scene.push_finite_quad(
                    Quad::new(hl_rect).with_background(theme.chrome.stack_frame_bg),
                );
            }

            // Merge conflict region highlights (Current / Base / Incoming)
            if !self.merge_conflicts.is_empty() {
                if let Some(bg) = conflict_tint_for_line(&self.merge_conflicts, line_idx, theme) {
                    let hl_rect = Rect::from_xywh(
                        code_min_x,
                        line_y,
                        code_area_w,
                        font.line_height,
                    );
                    scene.push_finite_quad(Quad::new(hl_rect).with_background(bg));
                }
            }

            // Bracket (vertical, horizontal & active) + indentation guides for this line
            if seg.is_first_segment {
                let mut drawn_guide_cols: Vec<usize> = Vec::new();
                if self.bracket_color_config.guides_enabled {
                    for (g_idx, g) in bracket_guides.iter().filter(|g| g.line == line_idx).enumerate()
                    {
                        drawn_guide_cols.push(g.column);
                        let gx = text_area_x + (g.column as f32 - scroll_left) * font.char_width;
                        if gx >= code_clip_rect.min_x()
                            && gx <= code_clip_rect.max_x()
                            && gx.is_finite()
                        {
                            let is_active_v = active_bracket_guide.as_ref().is_some_and(|ag| {
                                ag.vertical_guides
                                    .iter()
                                    .any(|av| av.line == line_idx && av.column == g.column)
                            });
                            let guide_color = if is_active_v {
                                active_bracket_guide
                                    .as_ref()
                                    .map_or(g.color, |ag| ag.color)
                            } else {
                                theme
                                    .editor_extra
                                    .indent_guide_color(g_idx, line_idx == primary_pos.line)
                            };
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(
                                    gx,
                                    line_y,
                                    if is_active_v { 1.5 } else { 1.0 },
                                    font.line_height,
                                ))
                                .with_background(guide_color),
                            );
                        }
                    }
                    // Horizontal bracket-pair connector guides on opening/closing lines
                    for hg in horizontal_bracket_guides.iter().filter(|h| h.line == line_idx) {
                        if hg.end_col > hg.start_col {
                            let hx0 = text_area_x
                                + (hg.start_col as f32 - scroll_left) * font.char_width;
                            let hx1 = text_area_x
                                + (hg.end_col as f32 - scroll_left) * font.char_width;
                            let cx0 = hx0.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            let cx1 = hx1.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            if cx1 > cx0 && cx0.is_finite() && cx1.is_finite() {
                                let hy = line_y + font.line_height - 1.5;
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(
                                        cx0,
                                        hy,
                                        cx1 - cx0,
                                        if hg.is_active { 1.5 } else { 1.0 },
                                    ))
                                    .with_background(hg.color),
                                );
                            }
                        }
                    }
                }
                if self.render_indent_guides {
                    let indent_cols = visible_indent_cols.get(&line_idx).copied().unwrap_or(0);
                    let num_guides = (indent_cols / tab_sz).min(64);
                    for level in 0..num_guides {
                        let col = level * tab_sz;
                        if drawn_guide_cols.contains(&col) {
                            continue;
                        }
                        let gx = text_area_x + (col as f32 - scroll_left) * font.char_width;
                        if gx >= code_clip_rect.min_x()
                            && gx <= code_clip_rect.max_x()
                            && gx.is_finite()
                        {
                            let is_active = active_indent_scope.is_some_and(
                                |(act_lvl, s_start, s_end)| {
                                    level == act_lvl && line_idx >= s_start && line_idx <= s_end
                                },
                            );
                            let guide_color =
                                theme.editor_extra.indent_guide_color(level, is_active);
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(gx, line_y, 1.0, font.line_height))
                                    .with_background(guide_color),
                            );
                        }
                    }
                }
            }

            let line_content = buf.get_line_content(line_idx).unwrap_or_default();
            let seg_text = line_content
                .get(seg.byte_start..seg.byte_end)
                .unwrap_or_default();
            // Like VS Code's `editor.stopRenderingLineAfter`, a very long segment draws and
            // measures only its first `STOP_RENDERING_LINE_AFTER_BYTES`; positions past that are
            // placed one character width apart. Shaping a 1 MB line on every frame froze the app.
            let text_render_end = if seg_text.len() > STOP_RENDERING_LINE_AFTER_BYTES {
                let mut cut = seg.byte_start + STOP_RENDERING_LINE_AFTER_BYTES;
                while cut > seg.byte_start && !line_content.is_char_boundary(cut) {
                    cut -= 1;
                }
                cut
            } else {
                usize::MAX
            };
            let (seg_text, rendered_utf16_cols, rendered_width) = if text_render_end == usize::MAX {
                (seg_text, usize::MAX, 0.0)
            } else {
                let shown = &line_content[seg.byte_start..text_render_end];
                (
                    shown,
                    shown.encode_utf16().count(),
                    font.line_full_width(shown, self.tab_size),
                )
            };
            let line_utf16_len: usize = line_content.chars().map(|c| c.len_utf16()).sum();
            let seg_origin_x = text_area_x - scroll_left * font.char_width
                + seg.wrapped_indent_cols as f32 * font.char_width;

            // Above-line CodeLens ViewZone rendering (zero code overlap!)
            if seg.is_first_segment && !codelens_zones.is_empty() {
                if let Some(zone) = codelens_zones.iter().find(|z| z.target_line == line_idx) {
                    let zone_top_y = line_y - zone.height;
                    let leading_ws_bytes = line_content
                        .bytes()
                        .take_while(|&b| b == b' ' || b == b'\t')
                        .count();
                    let indent_px =
                        font.line_prefix_width(&line_content, leading_ws_bytes, self.tab_size);
                    let indent_x = text_area_x - scroll_left * font.char_width + indent_px;
                    let _ = render_codelens_view_zone_above_line(
                        line_idx,
                        zone_top_y,
                        zone.height,
                        indent_x,
                        code_clip_rect,
                        &effective_lenses,
                        theme,
                        font,
                        scene,
                    );
                }
            }

            // Precompute non-overlapping `InlayLineLayout` when this line contains inlay hints
            let line_inlay_layout: Option<InlayLineLayout> = if seg.is_first_segment
                && seg.is_last_segment
                && !self.inlay_hints.is_empty()
                && self
                    .inlay_hints
                    .iter()
                    .any(|h| h.position.line == line_idx && !h.label.is_empty())
            {
                Some(InlayLineLayout::compute(
                    line_idx,
                    &line_content,
                    &self.inlay_hints,
                    font,
                    self.tab_size,
                ))
            } else {
                None
            };
            let col_to_seg_x = |u16_col: usize| -> f32 {
                let rel_col = u16_col.saturating_sub(seg.utf16_start);
                if rel_col > rendered_utf16_cols {
                    rendered_width + (rel_col - rendered_utf16_cols) as f32 * font.char_width
                } else if let Some(ref il) = line_inlay_layout {
                    il.utf16_col_to_x(&line_content, u16_col, font, self.tab_size)
                } else {
                    font.line_utf16_col_x(
                        seg_text,
                        u16_col.saturating_sub(seg.utf16_start),
                        self.tab_size,
                    )
                }
            };

            // 5b0. Occurrence & selection highlights (visible lines only, zero full-buffer copy)
            if let Some((ref target, is_sel_match, whole_word, ref skip_sel)) = occurrence_target {
                if !target.is_empty() && line_content.len() <= max_tok_len {
                    let mut search_from = 0usize;
                    let mut line_had_occ = false;
                    while search_from < line_content.len() {
                        let Some(rel) = line_content[search_from..].find(target.as_str()) else {
                            break;
                        };
                        let m_start = search_from + rel;
                        let m_end = m_start + target.len();
                        search_from = m_end;
                        if whole_word {
                            let prev_word = line_content[..m_start]
                                .chars()
                                .next_back()
                                .is_some_and(|c| is_word_boundary_char(c, &self.word_separators));
                            let next_word = line_content[m_end..]
                                .chars()
                                .next()
                                .is_some_and(|c| is_word_boundary_char(c, &self.word_separators));
                            if prev_word || next_word {
                                continue;
                            }
                        }
                        let u16_s = byte_offset_to_utf16_col(&line_content, m_start);
                        let u16_e = byte_offset_to_utf16_col(&line_content, m_end);
                        if let Some(sk) = skip_sel {
                            if sk.start().line == line_idx
                                && sk.end().line == line_idx
                                && sk.start().column == u16_s
                                && sk.end().column == u16_e
                            {
                                continue;
                            }
                        }
                        line_had_occ = true;
                        let seg_os = u16_s.clamp(seg.utf16_start, seg.utf16_end);
                        let seg_oe = u16_e.clamp(seg.utf16_start, seg.utf16_end);
                        if seg_oe > seg_os {
                            let sx = font.line_utf16_col_x(
                                seg_text,
                                seg_os - seg.utf16_start,
                                self.tab_size,
                            );
                            let ex = font.line_utf16_col_x(
                                seg_text,
                                seg_oe - seg.utf16_start,
                                self.tab_size,
                            );
                            let ox = seg_origin_x + sx;
                            let ow = (ex - sx).max(4.0);
                            let occ_bg = if is_sel_match {
                                theme.editor_extra.selection_highlight_bg
                            } else {
                                theme.editor_extra.word_highlight_bg
                            };
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(ox, line_y, ow, font.line_height))
                                    .with_background(occ_bg),
                            );
                        }
                    }
                    if line_had_occ && occurrence_ruler_lines.last() != Some(&line_idx) {
                        occurrence_ruler_lines.push(line_idx);
                    }
                }
            }

            // 5b0b. Linked editing range highlights
            if self.linked_editing_enabled && !self.linked_editing_ranges.is_empty() {
                for lr in &self.linked_editing_ranges {
                    if line_idx >= lr.start.line && line_idx <= lr.end.line {
                        let ls = if line_idx == lr.start.line { lr.start.column } else { 0 };
                        let le = if line_idx == lr.end.line { lr.end.column } else { line_utf16_len };
                        let seg_ls = ls.clamp(seg.utf16_start, seg.utf16_end);
                        let seg_le = le.clamp(seg.utf16_start, seg.utf16_end);
                        if seg_le > seg_ls {
                            let sx = font.line_utf16_col_x(
                                seg_text,
                                seg_ls - seg.utf16_start,
                                self.tab_size,
                            );
                            let ex = font.line_utf16_col_x(
                                seg_text,
                                seg_le - seg.utf16_start,
                                self.tab_size,
                            );
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(
                                    seg_origin_x + sx,
                                    line_y,
                                    (ex - sx).max(4.0),
                                    font.line_height,
                                ))
                                .with_background(theme.editor_extra.linked_editing_bg)
                                .with_border(theme.editor_extra.bracket_match_border, 1.0),
                            );
                        }
                    }
                }
            }

            // 5b. Selections intersecting this visual segment
            for sel in &self.cursor_state.selections {
                if !sel.is_empty() {
                    let min_pos = sel.start();
                    let max_pos = sel.end();

                    if line_idx >= min_pos.line && line_idx <= max_pos.line {
                        let line_start_col = if line_idx == min_pos.line { min_pos.column } else { 0 };
                        let line_end_col = if line_idx == max_pos.line {
                            max_pos.column
                        } else {
                            line_utf16_len
                        };

                        let seg_sel_start = line_start_col.clamp(seg.utf16_start, seg.utf16_end);
                        let seg_sel_end = line_end_col.clamp(seg.utf16_start, seg.utf16_end);

                        if seg_sel_end > seg_sel_start {
                            let start_x = col_to_seg_x(seg_sel_start);
                            let end_x = col_to_seg_x(seg_sel_end);
                            let sel_x = seg_origin_x + start_x;
                            let sel_w = (end_x - start_x).max(4.0);
                            let sel_rect = Rect::from_xywh(sel_x, line_y, sel_w, font.line_height);
                            let selection = if self.is_focused {
                                theme.editor_selection
                            } else {
                                theme.chrome.inactive_selection_bg
                            };
                            scene.push_finite_quad(Quad::new(sel_rect).with_background(selection));
                        }
                    }
                }
            }

            // 5b0c. Selection anchor decoration (`editor.action.setSelectionAnchor`)
            if let Some(anchor) = selection_anchor_pos.filter(|a| a.line == line_idx) {
                let on_seg = if seg.is_last_segment {
                    anchor.column >= seg.utf16_start
                } else {
                    anchor.column >= seg.utf16_start && anchor.column < seg.utf16_end
                };
                if on_seg {
                    let rel_x = col_to_seg_x(anchor.column);
                    let next_x = col_to_seg_x(anchor.column.saturating_add(1));
                    let cell_w = if next_x > rel_x {
                        (next_x - rel_x).max(font.char_width.max(4.0))
                    } else {
                        font.char_width.max(4.0)
                    };
                    let ax = seg_origin_x + rel_x;
                    let anchor_cell = Rect::from_xywh(ax, line_y, cell_w, font.line_height);
                    scene.push_finite_quad(
                        Quad::new(anchor_cell).with_background(theme.editor_selection),
                    );
                    let anchor_bar = Rect::from_xywh(ax, line_y, 2.0, font.line_height);
                    scene.push_finite_quad(
                        Quad::new(anchor_bar).with_background(theme.focus_border),
                    );
                }
            }

            // 5b1. Matching bracket pair highlights
            if let Some((b1, b2)) = matching_brackets {
                let bracket_bg = theme.editor_extra.bracket_match_bg;
                let bracket_border = theme.editor_extra.bracket_match_border;
                for bpos in [b1, b2] {
                    if bpos.line == line_idx {
                        let on_seg = bpos.column >= seg.utf16_start
                            && (seg.is_last_segment || bpos.column < seg.utf16_end);
                        if on_seg {
                            let rel_utf16 = bpos.column.saturating_sub(seg.utf16_start);
                            let bx_start =
                                font.line_utf16_col_x(seg_text, rel_utf16, self.tab_size);
                            let bx_end = font.line_utf16_col_x(
                                seg_text,
                                rel_utf16.saturating_add(1),
                                self.tab_size,
                            );
                            let bx = seg_origin_x + bx_start;
                            let bw = if bx_end > bx_start {
                                (bx_end - bx_start).max(4.0)
                            } else {
                                font.char_width.max(4.0)
                            };
                            let brect = Rect::from_xywh(bx, line_y, bw, font.line_height);
                            scene.push_finite_quad(
                                Quad::new(brect)
                                    .with_background(bracket_bg)
                                    .with_border_edges(bracket_border, Edges::all(1.0)),
                            );
                        }
                    }
                }
            }

            // 5b2. Find/Replace match highlights intersecting this visual segment
            if self.find_replace.is_visible {
                for (m_idx, m) in self.find_replace.matches.iter().enumerate() {
                    if line_idx >= m.range.start.line && line_idx <= m.range.end.line {
                        let line_start_col = if line_idx == m.range.start.line {
                            m.range.start.column
                        } else {
                            0
                        };
                        let line_end_col = if line_idx == m.range.end.line {
                            m.range.end.column
                        } else {
                            line_utf16_len
                        };
                        let seg_m_start = line_start_col.clamp(seg.utf16_start, seg.utf16_end);
                        let seg_m_end = line_end_col.clamp(seg.utf16_start, seg.utf16_end);
                        if seg_m_end > seg_m_start
                            || (seg_m_start == seg_m_end
                                && m.range.start == m.range.end
                                && line_idx == m.range.start.line
                                && seg_m_start >= seg.utf16_start
                                && (seg.is_last_segment || seg_m_start < seg.utf16_end))
                        {
                            let start_x = font.line_utf16_col_x(
                                seg_text,
                                seg_m_start - seg.utf16_start,
                                self.tab_size,
                            );
                            let end_x = font.line_utf16_col_x(
                                seg_text,
                                seg_m_end - seg.utf16_start,
                                self.tab_size,
                            );
                            let hl_x = seg_origin_x + start_x;
                            let hl_w = (end_x - start_x).max(4.0);
                            let hl_rect = Rect::from_xywh(hl_x, line_y, hl_w, font.line_height);
                            let is_current = self.find_replace.current_match == Some(m_idx);
                            let color = if is_current {
                                theme.chrome.find_match_bg
                            } else {
                                theme.chrome.find_match_highlight_bg
                            };
                            scene.push_finite_quad(Quad::new(hl_rect).with_background(color));
                        }
                    }
                }
            }

            // 5b3. Extension / Editor Decoration (`DecorationModel` / `TextEditorDecorationType`)
            // backgrounds, borders, and text-style overrides
            let mut line_decorations: Vec<(&EditorDecorationItem, DecorationTypeOptions)> =
                Vec::new();
            let mut dec_text_overrides: Vec<(usize, usize, Option<Rgba>, bool, bool)> = Vec::new();
            if self.decoration_model.has_typed_decorations() {
                for (item, eff) in self.decoration_model.typed_for_line(line_idx) {
                    if eff.background_color.is_some() || eff.border_color.is_some() {
                        let maybe_span = if eff.is_whole_line {
                            Some((bounds.min_x() + gutter_w, code_area_w))
                        } else {
                            let line_start_col = if line_idx == item.range.start.line {
                                item.range.start.column
                            } else {
                                0
                            };
                            let line_end_col = if line_idx == item.range.end.line {
                                item.range.end.column
                            } else {
                                line_utf16_len
                            };
                            let seg_d_start =
                                line_start_col.clamp(seg.utf16_start, seg.utf16_end);
                            let seg_d_end = line_end_col.clamp(seg.utf16_start, seg.utf16_end);
                            if seg_d_end > seg_d_start
                                || (seg_d_start == seg_d_end
                                    && item.range.start == item.range.end
                                    && line_idx == item.range.start.line
                                    && seg_d_start >= seg.utf16_start
                                    && (seg.is_last_segment || seg_d_start < seg.utf16_end))
                            {
                                let start_x = font.line_utf16_col_x(
                                    seg_text,
                                    seg_d_start - seg.utf16_start,
                                    self.tab_size,
                                );
                                let end_x = font.line_utf16_col_x(
                                    seg_text,
                                    seg_d_end - seg.utf16_start,
                                    self.tab_size,
                                );
                                let w = if seg_d_end > seg_d_start {
                                    (end_x - start_x).max(4.0)
                                } else {
                                    font.char_width.max(4.0)
                                };
                                Some((seg_origin_x + start_x, w))
                            } else {
                                None
                            }
                        };

                        if let Some((dx, dw)) = maybe_span {
                            if dx.is_finite()
                                && dw.is_finite()
                                && dw > 0.0
                                && dx + dw >= code_clip_rect.min_x()
                                && dx <= code_clip_rect.max_x()
                            {
                                let mut quad = Quad::new(Rect::from_xywh(
                                    dx,
                                    line_y,
                                    dw,
                                    font.line_height,
                                ));
                                if let Some(bg) = eff.background_color {
                                    quad = quad.with_background(decorations::apply_opacity(
                                        bg,
                                        eff.opacity,
                                    ));
                                }
                                if let Some(bc) = eff.border_color {
                                    quad = quad.with_border(
                                        decorations::apply_opacity(bc, eff.opacity),
                                        eff.border_width.max(1.0),
                                    );
                                }
                                scene.push_finite_quad(quad);
                            }
                        }
                    }

                    if eff.color.is_some() || eff.text_decoration.is_some() {
                        let (b_start, b_end) = if eff.is_whole_line {
                            (seg.byte_start, seg.byte_end)
                        } else {
                            let line_start_col = if line_idx == item.range.start.line {
                                item.range.start.column
                            } else {
                                0
                            };
                            let line_end_col = if line_idx == item.range.end.line {
                                item.range.end.column
                            } else {
                                line_utf16_len
                            };
                            (
                                utf16_col_to_byte_offset(&line_content, line_start_col)
                                    .clamp(seg.byte_start, seg.byte_end),
                                utf16_col_to_byte_offset(&line_content, line_end_col)
                                    .clamp(seg.byte_start, seg.byte_end),
                            )
                        };
                        if b_end > b_start {
                            let td_lower = eff
                                .text_decoration
                                .as_deref()
                                .map(str::to_ascii_lowercase);
                            let dec_u = td_lower
                                .as_deref()
                                .is_some_and(|t| t.contains("underline"));
                            let dec_s = td_lower
                                .as_deref()
                                .is_some_and(|t| t.contains("line-through"));
                            let dec_col = eff
                                .color
                                .map(|c| decorations::apply_opacity(c, eff.opacity));
                            dec_text_overrides.push((b_start, b_end, dec_col, dec_u, dec_s));
                        }
                    }

                    if eff.before.is_some() || eff.after.is_some() {
                        line_decorations.push((item, eff));
                    }
                }
            }

            // 5b3b. Simple `LineDecoration` items from `DecorationModel`
            if !self.decoration_model.is_empty() {
                for dec in self.decoration_model.for_line(line_idx) {
                    let line_start_col = if line_idx == dec.range.start.line {
                        dec.range.start.column
                    } else {
                        0
                    };
                    let line_end_col = if line_idx == dec.range.end.line {
                        dec.range.end.column
                    } else {
                        line_utf16_len
                    };
                    let dec_s = line_start_col.clamp(seg.utf16_start, seg.utf16_end);
                    let dec_e = line_end_col
                        .min(line_utf16_len)
                        .clamp(seg.utf16_start, seg.utf16_end);
                    let (dx, dw) = if dec.kind == DecorationKind::CurrentLine
                        || (line_start_col == 0 && line_end_col == usize::MAX)
                    {
                        (bounds.min_x() + gutter_w, code_area_w)
                    } else if dec_e > dec_s {
                        let sx =
                            font.line_utf16_col_x(seg_text, dec_s - seg.utf16_start, self.tab_size);
                        let ex =
                            font.line_utf16_col_x(seg_text, dec_e - seg.utf16_start, self.tab_size);
                        (seg_origin_x + sx, (ex - sx).max(4.0))
                    } else {
                        continue;
                    };
                    if !dx.is_finite() || !dw.is_finite() || dw <= 0.0 {
                        continue;
                    }
                    match dec.kind {
                        DecorationKind::SelectionHighlight => {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(dx, line_y, dw, font.line_height))
                                    .with_background(theme.editor_extra.selection_highlight_bg),
                            );
                        }
                        DecorationKind::WordHighlight => {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(dx, line_y, dw, font.line_height))
                                    .with_background(theme.editor_extra.word_highlight_bg),
                            );
                        }
                        DecorationKind::LinkedEditing => {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(dx, line_y, dw, font.line_height))
                                    .with_background(theme.editor_extra.linked_editing_bg),
                            );
                        }
                        DecorationKind::CurrentLine => {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(dx, line_y, dw, font.line_height))
                                    .with_background(theme.editor_current_line),
                            );
                        }
                        DecorationKind::ErrorSquiggle => {
                            let cs = dx.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            let ce = (dx + dw).clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            render_squiggly_wave(
                                scene,
                                cs,
                                ce,
                                line_y + font.line_height - 2.5,
                                theme.editor_error_foreground,
                            );
                        }
                        DecorationKind::WarningSquiggle => {
                            let cs = dx.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            let ce = (dx + dw).clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            render_squiggly_wave(
                                scene,
                                cs,
                                ce,
                                line_y + font.line_height - 2.5,
                                theme.editor_warning_foreground,
                            );
                        }
                        DecorationKind::InfoSquiggle => {
                            let cs = dx.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            let ce = (dx + dw).clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            render_squiggly_wave(
                                scene,
                                cs,
                                ce,
                                line_y + font.line_height - 2.5,
                                theme.editor_info_foreground,
                            );
                        }
                        DecorationKind::HintSquiggle => {
                            let cs = dx.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            let ce = (dx + dw).clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                            render_squiggly_wave(
                                scene,
                                cs,
                                ce,
                                line_y + font.line_height - 2.5,
                                theme.editor_hint_foreground,
                            );
                        }
                        DecorationKind::Custom(_) => {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(dx, line_y, dw, font.line_height))
                                    .with_border(theme.editor_info_foreground, 1.0),
                            );
                        }
                        DecorationKind::GitAdded
                        | DecorationKind::GitModified
                        | DecorationKind::GitDeleted
                        | DecorationKind::QuickFix
                        | DecorationKind::Breakpoint => {}
                    }
                }
            }

            let active_preedit = self.ime_composition.as_ref().filter(|c| {
                self.is_focused && !self.find_replace.is_visible && !c.text.is_empty()
            });
            let caret_byte_for_ime = active_preedit
                .filter(|_| line_idx == primary_pos.line)
                .and_then(|comp| {
                    let cb = utf16_col_to_byte_offset(&line_content, primary_pos.column);
                    if cb >= seg.byte_start
                        && cb <= seg.byte_end
                        && (seg.is_last_segment || cb < seg.byte_end)
                    {
                        Some((comp, cb))
                    } else {
                        None
                    }
                });
            let ime_preedit_w = caret_byte_for_ime.map_or(0.0, |(comp, _)| {
                font.line_full_width(&comp.text, self.tab_size)
            });

            // 5c. Text content for this visual segment. Like VS Code's
            // `editor.stopRenderingLineAfter`, a very long segment draws only its first
            // `STOP_RENDERING_LINE_AFTER_BYTES`; shaping a 1 MB line froze the app.
            if !seg_text.is_empty() {
                let push_slice = |scene: &mut Scene,
                                  b0: usize,
                                  b1: usize,
                                  color: Rgba,
                                  background: Option<Rgba>,
                                  bold: bool,
                                  italic: bool,
                                  underline: bool,
                                  strikethrough: bool| {
                    let b1 = b1.min(text_render_end);
                    if b1 <= b0
                        || !line_content.is_char_boundary(b0)
                        || !line_content.is_char_boundary(b1)
                    {
                        return;
                    }
                    let base_x = |b: usize| {
                        if let Some(ref il) = line_inlay_layout {
                            let u16_c = byte_offset_to_utf16_col(&line_content, b);
                            seg_origin_x + il.utf16_col_to_x(&line_content, u16_c, font, self.tab_size)
                        } else {
                            seg_origin_x
                                + font.line_prefix_width(
                                    seg_text,
                                    b.saturating_sub(seg.byte_start),
                                    self.tab_size,
                                )
                        }
                    };
                    let emit_subrange = |scene: &mut Scene,
                                         s0: usize,
                                         s1: usize,
                                         extra_shift: f32,
                                         eff_color: Rgba,
                                         eff_underline: bool,
                                         eff_strikethrough: bool| {
                        let emit_piece = |scene: &mut Scene, p0: usize, p1: usize, piece_x: f32| {
                            if p1 <= p0 {
                                return;
                            }
                            if let Some(bg_color) = background {
                                let w = font.line_full_width(&line_content[p0..p1], self.tab_size);
                                let x0 = piece_x;
                                let x1 = piece_x + w;
                                if x0.is_finite() && x1.is_finite() && x1 > x0 {
                                    let clamped_x0 =
                                        x0.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                                    let clamped_x1 =
                                        x1.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                                    if clamped_x1 > clamped_x0 {
                                        scene.push_finite_quad(
                                            Quad::new(Rect::from_xywh(
                                                clamped_x0,
                                                line_y,
                                                clamped_x1 - clamped_x0,
                                                font.line_height,
                                            ))
                                            .with_background(bg_color),
                                        );
                                    }
                                }
                            }
                            let mut pos = p0;
                            while pos < p1 {
                                let slice = &line_content[pos..p1];
                                if slice.starts_with('\t') {
                                    pos += 1;
                                    continue;
                                }
                                let end = slice.find('\t').map_or(p1, |rel| pos + rel);
                                let local_dx = if pos == p0 {
                                    0.0
                                } else {
                                    font.line_prefix_width(
                                        &line_content[p0..p1],
                                        pos - p0,
                                        self.tab_size,
                                    )
                                };
                                let known_w = if line_inlay_layout.is_none()
                                    && !bold
                                    && !italic
                                    && pos >= seg.byte_start
                                    && end <= seg.byte_end
                                {
                                    let x_s = font.line_prefix_width(
                                        seg_text,
                                        pos - seg.byte_start,
                                        self.tab_size,
                                    );
                                    let x_e = font.line_prefix_width(
                                        seg_text,
                                        end - seg.byte_start,
                                        self.tab_size,
                                    );
                                    let dx = x_e - x_s;
                                    (dx.is_finite() && dx > 0.0).then_some(dx)
                                } else {
                                    None
                                };
                                push_clipped_code_glyph_run_with_width(
                                    scene,
                                    &line_content[pos..end],
                                    piece_x + local_dx,
                                    line_y,
                                    eff_color,
                                    font,
                                    bold,
                                    italic,
                                    eff_underline,
                                    eff_strikethrough,
                                    code_clip_rect,
                                    self.tab_size,
                                    known_w,
                                );
                                pos = end;
                            }
                        };
                        if let Some(ref il) = line_inlay_layout {
                            for iseg in &il.segments {
                                if let InlayLineSegment::Text {
                                    byte_start,
                                    byte_end,
                                    x,
                                    ..
                                } = *iseg
                                {
                                    let a = s0.max(byte_start);
                                    let b = s1.min(byte_end);
                                    if b > a {
                                        let local_x = font.line_prefix_width(
                                            &line_content[byte_start..byte_end],
                                            a - byte_start,
                                            self.tab_size,
                                        );
                                        emit_piece(scene, a, b, seg_origin_x + x + local_x + extra_shift);
                                    }
                                }
                            }
                        } else {
                            emit_piece(scene, s0, s1, base_x(s0) + extra_shift);
                        }
                    };
                    let emit_with_ime = |scene: &mut Scene,
                                         r0: usize,
                                         r1: usize,
                                         eff_color: Rgba,
                                         eff_underline: bool,
                                         eff_strikethrough: bool| {
                        if let Some((_, cb)) = caret_byte_for_ime {
                            if r1 <= cb {
                                emit_subrange(
                                    scene,
                                    r0,
                                    r1,
                                    0.0,
                                    eff_color,
                                    eff_underline,
                                    eff_strikethrough,
                                );
                            } else if r0 >= cb {
                                emit_subrange(
                                    scene,
                                    r0,
                                    r1,
                                    ime_preedit_w,
                                    eff_color,
                                    eff_underline,
                                    eff_strikethrough,
                                );
                            } else {
                                emit_subrange(
                                    scene,
                                    r0,
                                    cb,
                                    0.0,
                                    eff_color,
                                    eff_underline,
                                    eff_strikethrough,
                                );
                                emit_subrange(
                                    scene,
                                    cb,
                                    r1,
                                    ime_preedit_w,
                                    eff_color,
                                    eff_underline,
                                    eff_strikethrough,
                                );
                            }
                        } else {
                            emit_subrange(
                                scene,
                                r0,
                                r1,
                                0.0,
                                eff_color,
                                eff_underline,
                                eff_strikethrough,
                            );
                        }
                    };
                    if dec_text_overrides.is_empty() {
                        emit_with_ime(scene, b0, b1, color, underline, strikethrough);
                    } else {
                        let mut splits = vec![b0, b1];
                        for &(ov_s, ov_e, _, _, _) in &dec_text_overrides {
                            if ov_s > b0 && ov_s < b1 && line_content.is_char_boundary(ov_s) {
                                splits.push(ov_s);
                            }
                            if ov_e > b0 && ov_e < b1 && line_content.is_char_boundary(ov_e) {
                                splits.push(ov_e);
                            }
                        }
                        splits.sort_unstable();
                        splits.dedup();
                        for pair in splits.windows(2) {
                            let (p0, p1) = (pair[0], pair[1]);
                            if p1 <= p0 {
                                continue;
                            }
                            let mut eff_color = color;
                            let mut eff_u = underline;
                            let mut eff_s = strikethrough;
                            for &(ov_s, ov_e, ov_col, ov_u, ov_st) in &dec_text_overrides {
                                if ov_s <= p0 && p1 <= ov_e {
                                    if let Some(c) = ov_col {
                                        eff_color = c;
                                    }
                                    eff_u |= ov_u;
                                    eff_s |= ov_st;
                                }
                            }
                            emit_with_ime(scene, p0, p1, eff_color, eff_u, eff_s);
                        }
                    }
                };

                let mut rendered_tokens = false;
                if line_content.len() <= max_tok_len {
                    let mut highlighter_guard = self.syntax_highlighter.lock();
                    if let Some(highlighter) = highlighter_guard.as_mut() {
                        let tokens = highlighter.get_line_tokens(line_idx, &line_content);
                        if !tokens.is_empty() {
                            rendered_tokens = true;
                            let mut last_byte = seg.byte_start;
                            for span in tokens {
                                let span_start = span
                                    .start
                                    .min(line_content.len())
                                    .clamp(seg.byte_start, seg.byte_end);
                                let span_end = span
                                    .end
                                    .min(line_content.len())
                                    .clamp(seg.byte_start, seg.byte_end);

                                if span_start > last_byte
                                    && line_content.is_char_boundary(last_byte)
                                    && line_content.is_char_boundary(span_start)
                                {
                                    push_slice(
                                        scene,
                                        last_byte,
                                        span_start,
                                        theme.editor_foreground,
                                        None,
                                        false,
                                        false,
                                        false,
                                        false,
                                    );
                                    last_byte = span_start;
                                }

                                if span_end > last_byte
                                    && span_start >= last_byte
                                    && line_content.is_char_boundary(span_start)
                                    && line_content.is_char_boundary(span_end)
                                {
                                    let span_color = span.color.unwrap_or(theme.editor_foreground);
                                    push_slice(
                                        scene,
                                        span_start,
                                        span_end,
                                        span_color,
                                        span.background,
                                        span.metadata.is_bold(),
                                        span.metadata.is_italic(),
                                        span.metadata.is_underline(),
                                        span.metadata.is_strikethrough(),
                                    );
                                    last_byte = span_end;
                                } else {
                                    last_byte = last_byte.max(span_end);
                                }
                            }

                            if last_byte < seg.byte_end && line_content.is_char_boundary(last_byte)
                            {
                                push_slice(
                                    scene,
                                    last_byte,
                                    seg.byte_end,
                                    theme.editor_foreground,
                                    None,
                                    false,
                                    false,
                                    false,
                                    false,
                                );
                            }
                        }
                    }
                }

                if !rendered_tokens {
                    push_slice(
                        scene,
                        seg.byte_start,
                        seg.byte_end,
                        theme.editor_foreground,
                        None,
                        false,
                        false,
                        false,
                        false,
                    );
                }

                // 5c2. Bracket-pair rainbow colorization overlay
                if self.bracket_color_config.enabled {
                    for bspan in bracket_spans.iter().filter(|b| {
                        b.line == line_idx
                            && b.byte_start >= seg.byte_start
                            && b.byte_end <= seg.byte_end
                    }) {
                        if line_content.is_char_boundary(bspan.byte_start)
                            && line_content.is_char_boundary(bspan.byte_end)
                        {
                            let ch_str = &line_content[bspan.byte_start..bspan.byte_end];
                            let shift = if caret_byte_for_ime
                                .is_some_and(|(_, cb)| bspan.byte_start >= cb)
                            {
                                ime_preedit_w
                            } else {
                                0.0
                            };
                            let bx = if let Some(ref il) = line_inlay_layout {
                                let u16_c = byte_offset_to_utf16_col(&line_content, bspan.byte_start);
                                seg_origin_x
                                    + il.utf16_col_to_x(&line_content, u16_c, font, self.tab_size)
                                    + shift
                            } else {
                                seg_origin_x
                                    + font.line_prefix_width(
                                        seg_text,
                                        bspan.byte_start.saturating_sub(seg.byte_start),
                                        self.tab_size,
                                    )
                                    + shift
                            };
                            push_clipped_code_glyph_run(
                                scene,
                                ch_str,
                                bx,
                                line_y,
                                bspan.color,
                                font,
                                false,
                                false,
                                false,
                                false,
                                code_clip_rect,
                                self.tab_size,
                            );
                        }
                    }
                }

                // 5c2b. `editor.renderWhitespace` (none / boundary / selection / trailing / all)
                if self.render_whitespace != RenderWhitespace::None {
                    let bytes = line_content.as_bytes();
                    let first_non_ws = bytes
                        .iter()
                        .position(|&b| b != b' ' && b != b'\t')
                        .unwrap_or(bytes.len());
                    let last_non_ws = bytes
                        .iter()
                        .rposition(|&b| b != b' ' && b != b'\t')
                        .map_or(0, |p| p + 1);
                    let has_any_sel = self.cursor_state.selections.iter().any(|s| !s.is_empty());
                    if self.render_whitespace != RenderWhitespace::Selection || has_any_sel {
                        let mut u16_col = seg.utf16_start;
                        for (rel_b, ch) in seg_text.char_indices() {
                            let ch_u16 = ch.len_utf16();
                            if ch == ' ' || ch == '\t' {
                                let abs_b = seg.byte_start + rel_b;
                                let show = match self.render_whitespace {
                                    RenderWhitespace::None => false,
                                    RenderWhitespace::All => true,
                                    RenderWhitespace::Trailing => abs_b >= last_non_ws,
                                    RenderWhitespace::Boundary => {
                                        ch == '\t'
                                            || abs_b < first_non_ws
                                            || abs_b >= last_non_ws
                                            || (abs_b > 0 && bytes.get(abs_b - 1) == Some(&b' '))
                                            || bytes.get(abs_b + 1) == Some(&b' ')
                                    }
                                    RenderWhitespace::Selection => {
                                        let pos = Position::new(line_idx, u16_col);
                                        self.cursor_state.selections.iter().any(|sel| {
                                            !sel.is_empty() && pos >= sel.start() && pos < sel.end()
                                        })
                                    }
                                };
                                if show {
                                    let wx = seg_origin_x
                                        + font.line_prefix_width(seg_text, rel_b, self.tab_size);
                                    if wx.is_finite()
                                        && wx + font.char_width >= code_clip_rect.min_x()
                                        && wx <= code_clip_rect.max_x()
                                    {
                                        let glyph = if ch == '\t' { "→" } else { "·" };
                                        scene.push_finite_text(
                                            GlyphRun::new(
                                                glyph.to_string(),
                                                Point::new(wx, line_y),
                                                Rect::from_xywh(
                                                    wx,
                                                    line_y,
                                                    font.char_width.max(4.0),
                                                    font.line_height,
                                                ),
                                                theme.editor_extra.whitespace_fg,
                                                font.font_size,
                                            )
                                            .with_font_metrics(font),
                                        );
                                    }
                                }
                            }
                            u16_col += ch_u16;
                        }
                    }
                }

                // 5c2c. `editor.renderControlCharacters`
                if self.render_control_characters {
                    for (rel_b, ch) in seg_text.char_indices() {
                        if let Some(label) = control_char_display(ch) {
                            let cx = seg_origin_x
                                + font.line_prefix_width(seg_text, rel_b, self.tab_size);
                            let badge_size = (font.font_size * 0.82).max(8.0);
                            let bw = font.text_width_sized(&label, badge_size).max(font.char_width);
                            if cx.is_finite()
                                && cx + bw >= code_clip_rect.min_x()
                                && cx <= code_clip_rect.max_x()
                            {
                                let badge_rect = Rect::from_xywh(
                                    cx,
                                    line_y + 1.0,
                                    bw + 2.0,
                                    (font.line_height - 2.0).max(4.0),
                                );
                                scene.push_finite_quad(
                                    Quad::new(badge_rect)
                                        .with_border(theme.editor_extra.unicode_highlight_border, 1.0)
                                        .with_corner_radius(2.0),
                                );
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        label,
                                        Point::new(cx + 1.0, line_y + 1.0),
                                        badge_rect,
                                        theme.editor_extra.unicode_highlight_border,
                                        badge_size,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                        }
                    }
                }
            }

            // 5c3. Inline IME preedit composition overlay with underlines
            if let Some((comp, cb)) = caret_byte_for_ime {
                let pre_x = seg_origin_x
                    + font.line_prefix_width(
                        seg_text,
                        cb.saturating_sub(seg.byte_start),
                        self.tab_size,
                    );
                render_ime_preedit(
                    scene,
                    comp,
                    pre_x,
                    line_y,
                    code_clip_rect,
                    font,
                    theme.editor_foreground,
                    theme.editor_foreground,
                    theme.editor_cursor,
                );
            }

            // Collapsed fold summary badge (" ...") on folded header lines
            if seg.is_last_segment && self.folding_model.is_collapsed(line_idx) {
                let badge_x = seg_origin_x + font.line_full_width(seg_text, self.tab_size);
                push_clipped_code_glyph_run(
                    scene,
                    " ...",
                    badge_x,
                    line_y,
                    theme.editor_line_number,
                    font,
                    false,
                    false,
                    false,
                    false,
                    code_clip_rect,
                    self.tab_size,
                );
            }

            // 5d. Diagnostics squiggly underlines on this segment
            for diag in self.diagnostics_for_line(line_idx) {
                let line_start_col = if line_idx == diag.range.start.line {
                    diag.range.start.column
                } else {
                    0
                };
                let line_end_col = if line_idx == diag.range.end.line {
                    diag.range.end.column
                } else {
                    line_utf16_len
                };

                if line_end_col <= seg.utf16_start && !seg.is_first_segment {
                    continue;
                }
                if line_start_col >= seg.utf16_end && !seg.is_last_segment && seg.utf16_end > seg.utf16_start {
                    continue;
                }

                let clamped_start = line_start_col.clamp(seg.utf16_start, seg.utf16_end);
                let clamped_end = line_end_col.clamp(seg.utf16_start, seg.utf16_end);
                let start_x = font.line_utf16_col_x(
                    seg_text,
                    clamped_start - seg.utf16_start,
                    self.tab_size,
                );
                let end_x = font.line_utf16_col_x(
                    seg_text,
                    clamped_end - seg.utf16_start,
                    self.tab_size,
                );

                let sq_x = seg_origin_x + start_x;
                let sq_w = (end_x - start_x).max(font.char_width.max(4.0));
                let sq_y = line_y + font.line_height - 2.5;

                let color = match diag.severity {
                    DiagnosticSeverity::Error => theme.editor_error_foreground,
                    DiagnosticSeverity::Warning => theme.editor_warning_foreground,
                    DiagnosticSeverity::Information => theme.editor_info_foreground,
                    DiagnosticSeverity::Hint => theme.editor_hint_foreground,
                };

                if sq_x.is_finite() && sq_y.is_finite() && !sq_w.is_nan() && sq_w > 0.0 {
                    let raw_end = sq_x + sq_w;
                    let clipped_start =
                        sq_x.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                    let clipped_end =
                        raw_end.clamp(code_clip_rect.min_x(), code_clip_rect.max_x());
                    render_squiggly_wave(scene, clipped_start, clipped_end, sq_y, color);
                }
            }

            // 5d2. Non-overlapping Inlay Hint badges, Document Link underlines, and Git Blame
            // (CodeLens items are rendered in above-line ViewZones above target lines.)
            if seg.is_last_segment
                && (line_inlay_layout.is_some()
                    || !self.document_links.is_empty()
                    || (self.inline_blame_enabled && line_idx == primary_pos.line))
            {
                if let Some(ref il) = line_inlay_layout {
                    let badge_font_size = font.font_size * 0.85;
                    for iseg in &il.segments {
                        if let InlayLineSegment::Hint {
                            hint_index,
                            badge_x,
                            badge_width,
                            ..
                        } = *iseg
                        {
                            if let Some(hint) = self.inlay_hints.get(hint_index) {
                                let hx = seg_origin_x + badge_x;
                                let rect = Rect::from_xywh(
                                    hx,
                                    line_y + 1.0,
                                    badge_width,
                                    (font.line_height - 2.0).max(4.0),
                                );
                                if rect.max_x() >= code_clip_rect.min_x()
                                    && rect.min_x() <= code_clip_rect.max_x()
                                    && rect.is_finite_positive()
                                {
                                    if let Some(rgba) = hint.color_swatch {
                                        lsp_widgets::push_color_swatch(
                                            scene,
                                            rect,
                                            rgba,
                                            font.font_size,
                                            theme.editor_background,
                                        );
                                        continue;
                                    }
                                    let (bg, fg) = if hint.is_type {
                                        (
                                            theme.editor_extra.inlay_hint_type_bg,
                                            theme.editor_extra.inlay_hint_type_fg,
                                        )
                                    } else {
                                        (
                                            theme.editor_extra.inlay_hint_parameter_bg,
                                            theme.editor_extra.inlay_hint_parameter_fg,
                                        )
                                    };
                                    scene.push_finite_quad(
                                        Quad::new(rect)
                                            .with_background(bg)
                                            .with_corner_radius(3.0),
                                    );
                                    let _ = push_label_glyph_runs(
                                        scene,
                                        &hint.label,
                                        Point::new(hx + 3.0, line_y + 1.0),
                                        rect,
                                        font,
                                        badge_font_size,
                                        fg,
                                        false,
                                        false,
                                        false,
                                    );
                                }
                            }
                        }
                    }
                }

                for link in &self.document_links {
                    if link.range.start.line != line_idx {
                        continue;
                    }
                    let sx = col_to_seg_x(link.range.start.column);
                    let ex = col_to_seg_x(link.range.end.column)
                        .max(sx + font.char_width.max(4.0));
                    let x = seg_origin_x + sx;
                    let w = (ex - sx).max(4.0);
                    let ul_rect = Rect::from_xywh(x, line_y + font.line_height - 2.0, w, 1.0);
                    if ul_rect.is_finite_positive() {
                        scene.push_finite_quad(
                            Quad::new(ul_rect).with_background(theme.editor_extra.link_active_fg),
                        );
                    }
                }

                if self.inline_blame_enabled && line_idx == primary_pos.line {
                    if let Some(blame_text) = self
                        .blame_annotations
                        .get(&line_idx)
                        .filter(|s| !s.is_empty())
                    {
                        let line_w = line_inlay_layout
                            .as_ref()
                            .map_or_else(
                                || bounded_line_width(font, &line_content, self.tab_size),
                                |il| il.total_width,
                            );
                        let bx = seg_origin_x + line_w + 3.0 * font.char_width;
                        let blame_size = font.font_size * 0.88;
                        let bw = font.text_width_sized(blame_text, blame_size);
                        let blame_rect = Rect::from_xywh(
                            bx,
                            line_y + 1.0,
                            bw,
                            (font.line_height - 2.0).max(4.0),
                        );
                        if blame_rect.max_x() >= code_clip_rect.min_x()
                            && blame_rect.min_x() <= code_clip_rect.max_x()
                            && blame_rect.is_finite_positive()
                        {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    blame_text.clone(),
                                    Point::new(bx, line_y + 1.0),
                                    blame_rect,
                                    Rgba::new(0.56, 0.59, 0.65, 0.65),
                                    blame_size,
                                )
                                .with_font_metrics(font),
                            );
                        }
                    }
                }
            }

            // 5d3. Decoration `before` / `after` inline virtual text attachments (e.g. Error Lens)
            if !line_decorations.is_empty() {
                let mut after_eol_x = seg_origin_x
                    + font.line_full_width(seg_text, self.tab_size)
                    + font.char_width * 2.0;
                for (item, eff) in &line_decorations {
                    if let Some(before) = &eff.before {
                        let on_start_seg = line_idx == item.range.start.line
                            && ((eff.is_whole_line && seg.is_first_segment)
                                || (item.range.start.column >= seg.utf16_start
                                    && (seg.is_last_segment
                                        || item.range.start.column < seg.utf16_end)));
                        if on_start_seg {
                            if let Some(text) =
                                before.content_text.as_deref().filter(|s| !s.is_empty())
                            {
                                let anchor_col = if eff.is_whole_line {
                                    seg.utf16_start
                                } else {
                                    item.range
                                        .start
                                        .column
                                        .clamp(seg.utf16_start, seg.utf16_end)
                                };
                                let margin_px = before.margin.as_deref().map_or(0.0, |m| {
                                    decorations::parse_css_margin_left_px(m, font.font_size)
                                });
                                let bx = seg_origin_x
                                    + font.line_utf16_col_x(
                                        seg_text,
                                        anchor_col - seg.utf16_start,
                                        self.tab_size,
                                    )
                                    + margin_px;
                                let tw = font.text_width(text).max(font.char_width);
                                if bx.is_finite()
                                    && tw.is_finite()
                                    && bx < code_clip_rect.max_x()
                                    && bx + tw > code_clip_rect.min_x()
                                {
                                    if let Some(bg) = before.background_color {
                                        scene.push_finite_quad(
                                            Quad::new(Rect::from_xywh(
                                                bx - 2.0,
                                                line_y,
                                                tw + 4.0,
                                                font.line_height,
                                            ))
                                            .with_background(decorations::apply_opacity(
                                                bg,
                                                eff.opacity,
                                            ))
                                            .with_corner_radius(2.0),
                                        );
                                    }
                                    let fg = before
                                        .color
                                        .map(|c| decorations::apply_opacity(c, eff.opacity))
                                        .unwrap_or(theme.editor_foreground);
                                    let bold = before
                                        .font_weight
                                        .as_deref()
                                        .is_some_and(decorations::is_bold_font_weight);
                                    let italic = before
                                        .font_style
                                        .as_deref()
                                        .is_some_and(|s| s.to_ascii_lowercase().contains("italic"));
                                    scene.push_finite_text(
                                        GlyphRun::new(
                                            text.to_string(),
                                            Point::new(bx, line_y),
                                            Rect::from_xywh(bx, line_y, tw, font.line_height),
                                            fg,
                                            font.font_size,
                                        )
                                        .with_style(bold, italic, false)
                                        .with_font_metrics(font),
                                    );
                                }
                            }
                        }
                    }

                    if let Some(after) = &eff.after {
                        let on_end_seg = line_idx == item.range.end.line
                            && ((eff.is_whole_line && seg.is_last_segment)
                                || (item.range.end.column >= seg.utf16_start
                                    && (seg.is_last_segment
                                        || item.range.end.column < seg.utf16_end)));
                        if on_end_seg {
                            if let Some(text) =
                                after.content_text.as_deref().filter(|s| !s.is_empty())
                            {
                                let margin_px = after.margin.as_deref().map_or(0.0, |m| {
                                    decorations::parse_css_margin_left_px(m, font.font_size)
                                });
                                let tw = font.text_width(text).max(font.char_width);
                                let ax = if eff.is_whole_line
                                    || item.range.end.column >= line_utf16_len
                                {
                                    let x = after_eol_x + margin_px;
                                    after_eol_x = x + tw + font.char_width;
                                    x
                                } else {
                                    let end_col = item
                                        .range
                                        .end
                                        .column
                                        .clamp(seg.utf16_start, seg.utf16_end);
                                    seg_origin_x
                                        + font.line_utf16_col_x(
                                            seg_text,
                                            end_col - seg.utf16_start,
                                            self.tab_size,
                                        )
                                        + margin_px
                                };
                                if ax.is_finite()
                                    && tw.is_finite()
                                    && ax < code_clip_rect.max_x()
                                    && ax + tw > code_clip_rect.min_x()
                                {
                                    if let Some(bg) = after.background_color {
                                        scene.push_finite_quad(
                                            Quad::new(Rect::from_xywh(
                                                ax - 2.0,
                                                line_y,
                                                tw + 4.0,
                                                font.line_height,
                                            ))
                                            .with_background(decorations::apply_opacity(
                                                bg,
                                                eff.opacity,
                                            ))
                                            .with_corner_radius(2.0),
                                        );
                                    }
                                    let fg = after
                                        .color
                                        .map(|c| decorations::apply_opacity(c, eff.opacity))
                                        .unwrap_or(theme.editor_foreground);
                                    let bold = after
                                        .font_weight
                                        .as_deref()
                                        .is_some_and(decorations::is_bold_font_weight);
                                    let italic = after
                                        .font_style
                                        .as_deref()
                                        .is_some_and(|s| s.to_ascii_lowercase().contains("italic"));
                                    scene.push_finite_text(
                                        GlyphRun::new(
                                            text.to_string(),
                                            Point::new(ax, line_y),
                                            Rect::from_xywh(ax, line_y, tw, font.line_height),
                                            fg,
                                            font.font_size,
                                        )
                                        .with_style(bold, italic, false)
                                        .with_font_metrics(font),
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // 5d4. Active snippet tabstop highlights (primary + linked mirror sites)
            if let Some(ref sess) = self.snippet_session {
                if !sess.finished {
                    if let Some(group) = sess.active_group_ref() {
                        let buf_len = buf.len();
                        for site in &group.sites {
                            let (sl, sc) = buf.offset_to_position(site.start.min(buf_len));
                            let (el, ec) = buf.offset_to_position(site.end.min(buf_len));
                            if line_idx >= sl && line_idx <= el {
                                let l_start = if line_idx == sl { sc } else { 0 };
                                let l_end = if line_idx == el { ec } else { line_utf16_len };
                                let seg_s = l_start.clamp(seg.utf16_start, seg.utf16_end);
                                let seg_e = l_end.clamp(seg.utf16_start, seg.utf16_end);
                                let sx = col_to_seg_x(seg_s);
                                let ex = col_to_seg_x(seg_e);
                                let rect = Rect::from_xywh(
                                    seg_origin_x + sx,
                                    line_y,
                                    (ex - sx).max(font.char_width.max(4.0)),
                                    font.line_height,
                                );
                                if rect.is_finite_positive() {
                                    scene.push_finite_quad(
                                        Quad::new(rect)
                                            .with_background(
                                                theme.editor_selection.with_alpha(0.18),
                                            )
                                            .with_border_edges(
                                                theme.editor_cursor.with_alpha(0.6),
                                                Edges::all(1.0),
                                            ),
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // 5e. Cursors on this visual segment (`editor.cursorStyle` + overtype + drag-drop caret)
            if self.is_focused && self.cursor_blink_visible {
                let eff_style = if self.overtype_mode && self.cursor_style == CursorStyle::Line {
                    CursorStyle::Block
                } else {
                    self.cursor_style
                };
                for sel in &self.cursor_state.selections {
                    if sel.active.line == line_idx {
                        let on_seg = if seg.is_last_segment {
                            sel.active.column >= seg.utf16_start
                        } else {
                            sel.active.column >= seg.utf16_start
                                && sel.active.column < seg.utf16_end
                        };
                        if on_seg {
                            if caret_byte_for_ime.is_some() && sel.active == primary_pos {
                                continue;
                            }
                            let extra_shift = if caret_byte_for_ime.is_some()
                                && sel.active.column >= primary_pos.column
                            {
                                ime_preedit_w
                            } else {
                                0.0
                            };
                            let rel_x = col_to_seg_x(sel.active.column);
                            let cursor_x = seg_origin_x + rel_x + extra_shift;
                            let next_x = col_to_seg_x(sel.active.column.saturating_add(1));
                            let cell_w = if next_x > rel_x {
                                (next_x - rel_x).max(font.char_width.max(4.0))
                            } else {
                                font.char_width.max(4.0)
                            };
                            match eff_style {
                                CursorStyle::Line => {
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(
                                            cursor_x,
                                            line_y,
                                            2.0,
                                            font.line_height,
                                        ))
                                        .with_background(theme.editor_cursor),
                                    );
                                }
                                CursorStyle::LineThin => {
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(
                                            cursor_x,
                                            line_y,
                                            1.0,
                                            font.line_height,
                                        ))
                                        .with_background(theme.editor_cursor),
                                    );
                                }
                                CursorStyle::Block => {
                                    let c = theme.editor_cursor;
                                    let block_bg = Rgba::new(c.r, c.g, c.b, (c.a * 0.55).max(0.35));
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(
                                            cursor_x,
                                            line_y,
                                            cell_w,
                                            font.line_height,
                                        ))
                                        .with_background(block_bg),
                                    );
                                }
                                CursorStyle::BlockOutline => {
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(
                                            cursor_x,
                                            line_y,
                                            cell_w,
                                            font.line_height,
                                        ))
                                        .with_border(theme.editor_cursor, 1.0),
                                    );
                                }
                                CursorStyle::Underline => {
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(
                                            cursor_x,
                                            line_y + font.line_height - 2.0,
                                            cell_w,
                                            2.0,
                                        ))
                                        .with_background(theme.editor_cursor),
                                    );
                                }
                                CursorStyle::UnderlineThin => {
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(
                                            cursor_x,
                                            line_y + font.line_height - 1.0,
                                            cell_w,
                                            1.0,
                                        ))
                                        .with_background(theme.editor_cursor),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if let DragSelectionMode::DragText {
                moved: true,
                drop_target,
                ..
            } = self.drag_mode
            {
                if drop_target.line == line_idx {
                    let on_seg = if seg.is_last_segment {
                        drop_target.column >= seg.utf16_start
                    } else {
                        drop_target.column >= seg.utf16_start && drop_target.column < seg.utf16_end
                    };
                    if on_seg {
                        let rel_x = font.line_utf16_col_x(
                            seg_text,
                            drop_target.column.saturating_sub(seg.utf16_start),
                            self.tab_size,
                        );
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(
                                seg_origin_x + rel_x,
                                line_y,
                                2.0,
                                font.line_height,
                            ))
                            .with_background(theme.editor_cursor),
                        );
                    }
                }
            }
        }

        // 5e2. Inline comment thread callout boxes for non-collapsed threads on visible lines
        if !self.comment_threads.is_empty() && code_area_w > 32.0 {
            for seg in &segments {
                if !seg.is_last_segment {
                    continue;
                }
                let line_idx = seg.buffer_line;
                let line_y = row_y_for_seg(seg);
                if !line_y.is_finite() {
                    continue;
                }
                let mut next_box_y = line_y + font.line_height + 2.0;
                for thread in self
                    .comment_threads
                    .iter()
                    .filter(|t| !t.collapsed && t.line == line_idx)
                {
                    let body_lines: Vec<&str> = thread.body.lines().take(4).collect();
                    let body_row_count = body_lines.len().max(1);
                    let header_h = font.line_height + 4.0;
                    let body_h = (body_row_count as f32) * font.line_height + 6.0;
                    let box_h = header_h + body_h + 6.0;
                    let box_w = (code_area_w - 24.0)
                        .min(560.0)
                        .max(160.0_f32.min(code_area_w - 8.0).max(24.0));
                    let box_x = code_clip_rect.min_x() + 12.0;
                    let box_y = if next_box_y + box_h > bounds.max_y() - 4.0
                        && line_y - box_h - 2.0 >= bounds.min_y()
                    {
                        line_y - box_h - 2.0
                    } else {
                        next_box_y.min((bounds.max_y() - box_h - 2.0).max(bounds.min_y()))
                    };
                    next_box_y = box_y + box_h + 4.0;

                    let card_rect = Rect::from_xywh(box_x, box_y, box_w, box_h);
                    if !card_rect.is_finite_positive() {
                        continue;
                    }
                    scene.push_finite_quad(
                        Quad::new(card_rect)
                            .with_background(theme.command_palette_bg)
                            .with_border(theme.panel_border, 1.0)
                            .with_corner_radius(4.0),
                    );
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(box_x, box_y, 3.0, box_h))
                            .with_background(theme.editor_info_foreground)
                            .with_corner_radius(2.0),
                    );

                    let header_y = box_y + 4.0;
                    let header_size = (font.font_size * 0.9).max(9.0);
                    let mut hx = box_x + 10.0;
                    let author_text = if thread.author.is_empty() {
                        "Comment"
                    } else {
                        thread.author.as_str()
                    };
                    let author_w =
                        measure_label_width_styled(author_text, font, header_size, true, false);
                    let _ = push_label_glyph_runs(
                        scene,
                        author_text,
                        Point::new(hx, header_y),
                        Rect::from_xywh(hx, header_y, author_w, font.line_height),
                        font,
                        header_size,
                        theme.editor_foreground,
                        true,
                        false,
                        false,
                    );
                    hx += author_w + 8.0;

                    if let Some(label) = thread.label.as_deref().filter(|s| !s.is_empty()) {
                        let lbl_size = (font.font_size * 0.82).max(8.0);
                        let lbl_w = measure_label_width(label, font, lbl_size);
                        let pill_rect = Rect::from_xywh(
                            hx,
                            header_y + 1.0,
                            lbl_w + 10.0,
                            (font.line_height - 2.0).max(12.0),
                        );
                        if pill_rect.max_x() < box_x + box_w - 6.0 {
                            scene.push_finite_quad(
                                Quad::new(pill_rect)
                                    .with_background(
                                        theme.editor_info_foreground.with_alpha(0.2),
                                    )
                                    .with_corner_radius(3.0),
                            );
                            let _ = push_label_glyph_runs(
                                scene,
                                label,
                                Point::new(hx + 5.0, header_y + 1.0),
                                Rect::from_xywh(hx + 5.0, header_y + 1.0, lbl_w, font.line_height),
                                font,
                                lbl_size,
                                theme.editor_info_foreground,
                                false,
                                false,
                                false,
                            );
                            hx += lbl_w + 16.0;
                        }
                    }

                    if thread.comment_count > 1 {
                        let count_str = format!("({} comments)", thread.comment_count);
                        let count_size = (font.font_size * 0.82).max(8.0);
                        let cw = measure_label_width(&count_str, font, count_size);
                        if hx + cw < box_x + box_w - 6.0 {
                            let _ = push_label_glyph_runs(
                                scene,
                                &count_str,
                                Point::new(hx, header_y + 1.0),
                                Rect::from_xywh(hx, header_y + 1.0, cw, font.line_height),
                                font,
                                count_size,
                                theme.editor_line_number,
                                false,
                                false,
                                false,
                            );
                        }
                    }

                    let body_size = (font.font_size * 0.94).max(9.0);
                    let body_max_w = (box_w - 18.0).max(16.0);
                    for (idx, body_line) in body_lines.iter().enumerate() {
                        if body_line.is_empty() {
                            continue;
                        }
                        let by = box_y + header_h + 2.0 + (idx as f32) * font.line_height;
                        let bw = measure_label_width(body_line, font, body_size).min(body_max_w);
                        let _ = push_label_glyph_runs(
                            scene,
                            body_line,
                            Point::new(box_x + 10.0, by),
                            Rect::from_xywh(box_x + 10.0, by, bw.max(4.0), font.line_height),
                            font,
                            body_size,
                            theme.editor_foreground,
                            false,
                            false,
                            false,
                        );
                    }
                }
            }
        }

        scene.pop_clip();

        // 5f. Minimap (`render_minimap_extended`: Blocks/Characters, git/find/selection/error markers,
        //     cached `MARK:` section headers, configurable `side` and `autohide`)
        if let Some(mm_rect) = mm_rect {
            let layout = minimap::MinimapLayout::compute(
                mm_rect,
                line_count,
                buf_scroll_top_for_mm,
                bounds.height(),
                font.line_height,
            );
            let mut mm_state = self.minimap_state.clone();
            mm_state.enabled = self.minimap_enabled && self.minimap_state.enabled;
            mm_state.width = self.minimap_width;
            mm_state.dragging = self.minimap_dragging || self.minimap_state.dragging;

            let git_changes: Vec<(usize, MinimapGitChangeKind)> = self
                .git_diff_lines
                .iter()
                .take(1024)
                .map(|(&l, &k)| {
                    let mk = match k {
                        GitGutterChangeKind::Added => MinimapGitChangeKind::Added,
                        GitGutterChangeKind::Modified => MinimapGitChangeKind::Modified,
                        GitGutterChangeKind::Deleted => MinimapGitChangeKind::Deleted,
                    };
                    (l, mk)
                })
                .collect();
            let find_matches = if self.find_replace.is_visible {
                self.find_replace
                    .match_marker_lines()
                    .into_iter()
                    .take(1024)
                    .collect()
            } else {
                Vec::new()
            };
            let selections = self
                .cursor_state
                .selections
                .iter()
                .filter(|s| !s.is_empty())
                .take(64)
                .map(|s| (s.start().line, s.end().line))
                .collect();
            let markers = MinimapMarkers {
                diagnostics: self.diagnostics.clone(),
                git_changes,
                find_matches,
                selections,
                section_headers: self.cached_minimap_section_headers(&buf),
            };
            let empty_hl: Mutex<Option<SyntaxHighlighter>> = Mutex::new(None);
            let mm_highlighter = if is_large_doc {
                &empty_hl
            } else {
                &self.syntax_highlighter
            };
            minimap::render_minimap_extended(
                &layout,
                &buf,
                mm_highlighter,
                &markers,
                primary_pos.line,
                &mm_state,
                theme,
                Some(font),
                scene,
            );
        }

        // Release buffer lock before calling helpers that acquire `buffer.read()`
        let has_snippet_choice = self
            .snippet_session
            .as_ref()
            .is_some_and(|s| !s.finished && s.is_choice_dropdown_open());
        let needs_cursor_anchor = self.autocomplete.is_visible
            || self.signature_help.is_visible
            || self.rename_input.is_visible
            || self.inline_message.is_some()
            || has_snippet_choice;
        let cursor_anchor_pt = if needs_cursor_anchor {
            self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                let (ac_row, _ac_col) =
                    visual.buffer_pos_to_visual(primary_pos, &buf, &self.folding_model);
                let (rel_x, seg_extra_y) = if let Some(seg) = visual.segment_at(ac_row, &buf) {
                    let lc = buf.get_line_content(seg.buffer_line).unwrap_or_default();
                    let seg_slice = lc
                        .get(seg.byte_start..seg.byte_end)
                        .unwrap_or_default();
                    let rel_col = if primary_pos.line == seg.buffer_line {
                        primary_pos.column.saturating_sub(seg.utf16_start)
                    } else {
                        seg.utf16_end.saturating_sub(seg.utf16_start)
                    };
                    let rx = seg.wrapped_indent_cols as f32 * font.char_width
                        + font.line_utf16_col_x(seg_slice, rel_col, self.tab_size);
                    let ey = self.extra_view_zone_y_before_line(
                        seg.buffer_line,
                        &codelens_zones,
                        peek_zone_h,
                    ) - scroll_base_y;
                    (rx, ey)
                } else {
                    (0.0, 0.0)
                };
                let px = text_area_x - scroll_left * font.char_width + rel_x;
                let py =
                    bounds.min_y() + (ac_row as f32 - scroll_top) * font.line_height + seg_extra_y;
                (px.is_finite() && py.is_finite()).then_some(Point::new(px, py))
            })
        } else {
            None
        };
        let autocomplete_pos = if self.autocomplete.is_visible {
            cursor_anchor_pt.map(|p| (p.x, p.y))
        } else {
            None
        };
        let sticky_lines = if self.sticky_scroll_enabled && !is_large_doc && !segments.is_empty() {
            let sticky_cfg = StickyScrollConfig {
                enabled: self.sticky_scroll_enabled,
                max_lines: self.sticky_scroll_max_lines,
            };
            self.sticky_scroll_model.compute_lines(
                &buf,
                segments[0].buffer_line,
                &sticky_cfg,
                self.detected_language_id().as_deref(),
            )
        } else {
            Vec::new()
        };
        drop(buf);

        if !sticky_lines.is_empty() {
            let _ = render_sticky_scroll_aligned(
                &sticky_lines,
                self.sticky_scroll_model.hovered_index,
                bounds,
                gutter_w,
                code_min_x,
                code_area_w,
                scroll_left,
                theme,
                font,
                scene,
            );
        }

        // 5g. Vertical & Horizontal Scrollbar tracks, thumbs, and Overview Ruler markers.
        // Sliders show only when the content overflows, while the pointer is over the editor,
        // and fade out after it leaves (VS Code's `scrollbar.vertical: auto`).
        let now = Instant::now();
        self.scrollbar_fade
            .note_scroll(self.scroll_top, self.scroll_left, now);
        let slider_opacity = self.scrollbar_slider_opacity(now);
        if let Some(vtrack) = self.vertical_scrollbar_rect(bounds, gutter_w) {
            if total_rows > 1 {
                let thumb_bg = if self
                    .scrollbar_dragging
                    .is_some_and(|d| d.axis == ScrollbarAxis::Vertical)
                {
                    theme.interactive.scrollbar_slider_active_bg
                } else {
                    theme.widgets.scrollbar_slider
                };
                scene.push_finite_quad(
                    Quad::new(vtrack)
                        .with_background(theme.editor_extra.overview_ruler_bg)
                        .with_border_edges(
                            theme.editor_extra.overview_ruler_border,
                            Edges::new(0.0, 0.0, 0.0, 1.0),
                        ),
                );
                let overflows = total_rows as f32 * font.line_height > vtrack.height()
                    || self.scroll_top > 0.0;
                if overflows && slider_opacity > 0.0 {
                    let vthumb = self.vertical_thumb_rect(vtrack, total_rows, font);
                    scene.push_finite_quad(
                        Quad::new(vthumb)
                            .with_background(thumb_bg.with_alpha(thumb_bg.a * slider_opacity))
                            .with_corner_radius(3.0),
                    );
                }
            }

            // Ticks sit where the line is within the scrollable height, so that in a short file
            // they line up with the text instead of spreading over the whole ruler.
            let vis_rows = (vtrack.height() / font.line_height.max(1.0)).max(1.0);
            let denom = line_count.saturating_sub(1) as f32 + vis_rows;
            let inner_x = vtrack.min_x() + 1.0;
            let inner_w = (vtrack.width() - 2.0).max(2.0);
            let lane_w = (inner_w / 3.0).max(2.0);
            let right_lane_x = inner_x + lane_w * 2.0;
            let right_lane_w = (inner_w - lane_w * 2.0).max(2.0);
            let push_ruler_tick = |scene: &mut Scene, line: usize, x: f32, w: f32, h: f32, color: Rgba| {
                let frac = (line as f32 / denom).clamp(0.0, 1.0);
                let tick_y = vtrack.min_y() + frac * (vtrack.height() - h).max(0.0);
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(x, tick_y, w, h)).with_background(color),
                );
            };

            // Left lane: Git diff markers (`git_diff_lines`)
            for (&line, &kind) in self.git_diff_lines.iter().take(512) {
                let color = match kind {
                    GitGutterChangeKind::Added => theme.editor_extra.overview_ruler_added,
                    GitGutterChangeKind::Modified => theme.editor_extra.overview_ruler_modified,
                    GitGutterChangeKind::Deleted => theme.editor_extra.overview_ruler_deleted,
                };
                push_ruler_tick(scene, line, inner_x, lane_w, 3.0, color);
            }

            // Center lane: Find matches, occurrence highlights, matching brackets, and selections
            if self.find_replace.is_visible {
                for m in self.find_replace.matches.iter().take(512) {
                    push_ruler_tick(
                        scene,
                        m.range.start.line,
                        inner_x + lane_w,
                        lane_w,
                        3.0,
                        theme.editor_extra.overview_ruler_find_match,
                    );
                }
            }
            for &occ_line in occurrence_ruler_lines.iter().take(256) {
                push_ruler_tick(
                    scene,
                    occ_line,
                    inner_x + lane_w,
                    lane_w,
                    2.0,
                    theme.editor_extra.overview_ruler_word_highlight,
                );
            }
            if let Some((b1, b2)) = matching_brackets {
                push_ruler_tick(
                    scene,
                    b1.line,
                    inner_x + lane_w,
                    lane_w,
                    2.0,
                    theme.editor_extra.overview_ruler_bracket_match,
                );
                if b2.line != b1.line {
                    push_ruler_tick(
                        scene,
                        b2.line,
                        inner_x + lane_w,
                        lane_w,
                        2.0,
                        theme.editor_extra.overview_ruler_bracket_match,
                    );
                }
            }
            if self.is_focused && total_rows > 1 {
                for sel in self.cursor_state.selections.iter().take(32) {
                    push_ruler_tick(
                        scene,
                        sel.active.line,
                        inner_x + lane_w,
                        lane_w,
                        2.0,
                        theme.editor_extra.overview_ruler_selection_highlight,
                    );
                }
            }

            // Right lane: Diagnostics markers
            for diag in self.diagnostics.iter().take(512) {
                let tick_color = match diag.severity {
                    DiagnosticSeverity::Error => theme.editor_extra.overview_ruler_error,
                    DiagnosticSeverity::Warning => theme.editor_extra.overview_ruler_warning,
                    DiagnosticSeverity::Information | DiagnosticSeverity::Hint => {
                        theme.editor_extra.overview_ruler_info
                    }
                };
                push_ruler_tick(
                    scene,
                    diag.range.start.line,
                    right_lane_x,
                    right_lane_w,
                    3.0,
                    tick_color,
                );
            }

            // Simple `LineDecoration` markers from `DecorationModel`
            if !self.decoration_model.is_empty() {
                for dec in self.decoration_model.all().iter().take(512) {
                    let dec_line = dec.range.start.line;
                    match dec.kind {
                        DecorationKind::GitAdded => push_ruler_tick(
                            scene,
                            dec_line,
                            inner_x,
                            lane_w,
                            3.0,
                            theme.editor_extra.overview_ruler_added,
                        ),
                        DecorationKind::GitModified => push_ruler_tick(
                            scene,
                            dec_line,
                            inner_x,
                            lane_w,
                            3.0,
                            theme.editor_extra.overview_ruler_modified,
                        ),
                        DecorationKind::GitDeleted => push_ruler_tick(
                            scene,
                            dec_line,
                            inner_x,
                            lane_w,
                            3.0,
                            theme.editor_extra.overview_ruler_deleted,
                        ),
                        DecorationKind::ErrorSquiggle => push_ruler_tick(
                            scene,
                            dec_line,
                            right_lane_x,
                            right_lane_w,
                            3.0,
                            theme.editor_extra.overview_ruler_error,
                        ),
                        DecorationKind::WarningSquiggle => push_ruler_tick(
                            scene,
                            dec_line,
                            right_lane_x,
                            right_lane_w,
                            3.0,
                            theme.editor_extra.overview_ruler_warning,
                        ),
                        DecorationKind::InfoSquiggle | DecorationKind::HintSquiggle => {
                            push_ruler_tick(
                                scene,
                                dec_line,
                                right_lane_x,
                                right_lane_w,
                                3.0,
                                theme.editor_extra.overview_ruler_info,
                            )
                        }
                        DecorationKind::SelectionHighlight => push_ruler_tick(
                            scene,
                            dec_line,
                            inner_x + lane_w,
                            lane_w,
                            2.0,
                            theme.editor_extra.overview_ruler_selection_highlight,
                        ),
                        DecorationKind::WordHighlight => push_ruler_tick(
                            scene,
                            dec_line,
                            inner_x + lane_w,
                            lane_w,
                            2.0,
                            theme.editor_extra.overview_ruler_word_highlight,
                        ),
                        DecorationKind::Custom(_) => push_ruler_tick(
                            scene,
                            dec_line,
                            inner_x,
                            inner_w,
                            3.0,
                            theme.editor_info_foreground,
                        ),
                        _ => {}
                    }
                }
            }

            // Overview ruler markers from `DecorationModel` / `TextEditorDecorationType`
            if self.decoration_model.has_typed_decorations() {
                for OverviewRulerMarker { line, color, lane } in
                    self.decoration_model.overview_ruler_markers().into_iter().take(512)
                {
                    let (tick_x, tick_w) = match lane {
                        1 => (inner_x, lane_w),
                        2 => (inner_x + lane_w, lane_w),
                        4 => (right_lane_x, right_lane_w),
                        _ => (inner_x, inner_w),
                    };
                    push_ruler_tick(scene, line, tick_x, tick_w, 3.0, color);
                }
            }
        }
        if let Some((htrack, max_sl)) =
            self.horizontal_scrollbar_rect_with_max_scroll(bounds, gutter_w, font)
        {
            let char_w = font.char_width.max(1.0);
            let visible_cols = ((code_area_w - 8.0).max(0.0) / char_w).max(1.0);
            let thumb_bg = if self
                .scrollbar_dragging
                .is_some_and(|d| d.axis == ScrollbarAxis::Horizontal)
            {
                theme.interactive.scrollbar_slider_active_bg
            } else {
                theme.widgets.scrollbar_slider
            };
            scene.push_finite_quad(
                Quad::new(htrack).with_background(theme.editor_extra.overview_ruler_bg),
            );
            if slider_opacity > 0.0 {
                let hthumb = self.horizontal_thumb_rect(htrack, max_sl, visible_cols);
                scene.push_finite_quad(
                    Quad::new(hthumb)
                        .with_background(thumb_bg.with_alpha(thumb_bg.a * slider_opacity))
                        .with_corner_radius(3.0),
                );
            }
        }

        // 6. Autocomplete Popover Overlay
        if let Some((cursor_x, cursor_y)) = autocomplete_pos {
            if cursor_x.is_finite() && cursor_y.is_finite() {
                self.autocomplete.render(
                    Point::new(cursor_x, cursor_y),
                    bounds,
                    theme,
                    font,
                    scene,
                );
            }
        }

        // 7. Error hover tooltip overlay (or LSP hover card if no diagnostic hover is active)
        if let (Some(diag), Some(mouse_pt)) = (&self.hovered_diagnostic, self.hover_position) {
            let header_text = diag.formatted_header();
            let message_text = &diag.message;

            let header_size = font.font_size * 0.9;
            let header_w =
                measure_label_width_styled(&header_text, font, header_size, true, false);
            let message_w = measure_label_width(message_text, font, font.font_size);
            let card_rect = Self::hover_card_bounds(diag, mouse_pt, bounds, font);
            if card_rect.is_finite() {
                let card_x = card_rect.min_x();
                let card_y = card_rect.min_y();
                let card_h = card_rect.height();
                scene.push_finite_shadow(
                    Shadow {
                        bounds: card_rect,
                        offset: Point::new(0.0, 4.0),
                        blur: 10.0,
                        spread: 0.0,
                        color: Rgba::new(0.0, 0.0, 0.0, 0.35),
                    },
                );

                let sev_color = match diag.severity {
                    DiagnosticSeverity::Error => theme.editor_error_foreground,
                    DiagnosticSeverity::Warning => theme.editor_warning_foreground,
                    DiagnosticSeverity::Information => theme.editor_info_foreground,
                    DiagnosticSeverity::Hint => theme.editor_hint_foreground,
                };

                scene.push_finite_quad(
                    Quad::new(card_rect)
                        .with_background(theme.command_palette_bg)
                        .with_border_edges(theme.panel_border, Edges::all(1.0))
                        .with_corner_radius(4.0),
                );

                let bar_rect = Rect::from_xywh(card_x, card_y, 4.0, card_h);
                scene.push_finite_quad(
                    Quad::new(bar_rect)
                        .with_background(sev_color)
                        .with_corner_radius(2.0),
                );

                let header_pt = Point::new(card_x + 10.0, card_y + 6.0);
                let _ = push_label_glyph_runs(
                    scene,
                    &header_text,
                    header_pt,
                    Rect::from_xywh(header_pt.x, header_pt.y, header_w, font.line_height),
                    font,
                    header_size,
                    sev_color,
                    true,
                    false,
                    false,
                );

                let msg_pt = Point::new(card_x + 10.0, card_y + 6.0 + font.line_height);
                let _ = push_label_glyph_runs(
                    scene,
                    message_text,
                    msg_pt,
                    Rect::from_xywh(msg_pt.x, msg_pt.y, message_w, font.line_height),
                    font,
                    font.font_size,
                    theme.editor_foreground,
                    false,
                    false,
                    false,
                );
            }
        } else if let Some(mouse_pt) = self
            .hover_position
            .filter(|_| self.hovered_selection_anchor && self.selection_anchor_offset.is_some())
        {
            let text = "Selection Anchor";
            let card_rect = Self::selection_anchor_hover_bounds(mouse_pt, bounds, font);
            if card_rect.is_finite() {
                scene.push_finite_shadow(Shadow {
                    bounds: card_rect,
                    offset: Point::new(0.0, 3.0),
                    blur: 8.0,
                    spread: 0.0,
                    color: Rgba::new(0.0, 0.0, 0.0, 0.30),
                });
                scene.push_finite_quad(
                    Quad::new(card_rect)
                        .with_background(theme.widgets.hover_bg)
                        .with_border_edges(theme.widgets.hover_border, Edges::all(1.0))
                        .with_corner_radius(3.0),
                );
                let text_w = measure_label_width(text, font, font.font_size);
                let text_pt = Point::new(card_rect.min_x() + 8.0, card_rect.min_y() + 5.0);
                let _ = push_label_glyph_runs(
                    scene,
                    text,
                    text_pt,
                    Rect::from_xywh(text_pt.x, text_pt.y, text_w, font.line_height),
                    font,
                    font.font_size,
                    theme.interactive.hover_widget_fg,
                    false,
                    false,
                    false,
                );
            }
        } else if let Some(hover) = &self.lsp_hover {
            if !hover.contents.trim().is_empty() {
                let color_theme = self.syntax_highlighter.lock().as_ref().map_or_else(
                    rustcode_platform::theme::ThemeService::default_dark_theme,
                    |sh| sh.theme().clone(),
                );
                let anchor_pos = hover.range.map_or(primary_pos, |r| r.start);
                let anchor_line = self.buffer.read().get_line_content(anchor_pos.line);
                let hover_extra_y = self.extra_view_zone_y_before_line(
                    anchor_pos.line,
                    &codelens_zones,
                    peek_zone_h,
                ) - scroll_base_y;
                let hover_scroll_top = scroll_top - hover_extra_y / font.line_height.max(1.0);
                let base_dir = self
                    .document
                    .as_ref()
                    .and_then(|d| d.read().path.as_ref().and_then(|p| p.parent().map(std::path::Path::to_path_buf)));
                let mut hover_surface = self.hover_surface.lock();
                let hover_left_offset = (code_min_x - bounds.min_x()).max(gutter_w);
                let _ = lsp_widgets::render_markdown_hover_popover_interactive(
                    &hover.contents,
                    anchor_pos,
                    anchor_line.as_deref(),
                    scroll_left,
                    hover_scroll_top,
                    hover_left_offset,
                    bounds,
                    theme,
                    font,
                    &color_theme,
                    self.tab_size,
                    base_dir.as_deref(),
                    &mut hover_surface,
                    scene,
                );
            }
        }

        // 8. Find & Replace widget overlay
        if self.find_replace.is_visible {
            self.find_replace.render(bounds, theme, font, scene);
        }

        // 8b. Signature Help widget overlay
        if self.signature_help.is_visible {
            if let Some(anchor) = cursor_anchor_pt {
                self.signature_help
                    .render(anchor, bounds, theme, font, scene);
            }
        }

        // 8c. Peek References / Implementations / Type Definitions inline ViewZone
        if self.peek_view.is_visible {
            if let Some(anchor_y) = peek_anchor_bottom_y {
                let _ = self
                    .peek_view
                    .render_view_zone(anchor_y, bounds, theme, font, scene);
            } else {
                self.peek_view.render(bounds, theme, font, scene);
            }
        }

        // 8d. Inline Rename input widget overlay
        if self.rename_input.is_visible {
            if let Some(anchor) = cursor_anchor_pt {
                self.rename_input
                    .render(anchor, bounds, theme, font, scene);
            }
        }

        // 8d2. Inline message at the cursor ("No definition found for 'x'")
        if let (Some(message), Some(anchor)) = (self.visible_inline_message(), cursor_anchor_pt) {
            render_inline_message(message, anchor, bounds, theme, font, scene);
        }

        // 8e. Live Snippet Choice Dropdown UI overlay (`${1|a,b,c|}`)
        if let Some(ref sess) = self.snippet_session {
            if !sess.finished && sess.is_choice_dropdown_open() {
                let choices = sess.active_choices();
                if let (false, Some(anchor)) = (choices.is_empty(), cursor_anchor_pt) {
                    let row_h = 22.0_f32;
                    let selected = sess
                        .active_group_ref()
                        .map_or(0, |g| g.current_choice)
                        .min(choices.len().saturating_sub(1));
                    let max_label_w = choices
                        .iter()
                        .map(|c| measure_label_width(c, font, font.font_size))
                        .fold(100.0_f32, f32::max);
                    let pop_w = (max_label_w + 24.0).clamp(120.0, (bounds.width() - 16.0).max(120.0));
                    let max_visible = 8usize;
                    let visible_n = choices.len().min(max_visible);
                    let win_start = if selected >= visible_n {
                        selected + 1 - visible_n
                    } else {
                        0
                    }
                    .min(choices.len().saturating_sub(visible_n));
                    let pop_h = visible_n as f32 * row_h + 4.0;
                    let mut px = anchor.x;
                    let mut py = anchor.y + font.line_height + 2.0;
                    if py + pop_h > bounds.max_y() - 4.0 {
                        py = (anchor.y - pop_h - 2.0).max(bounds.min_y() + 2.0);
                    }
                    if px + pop_w > bounds.max_x() - 4.0 {
                        px = (bounds.max_x() - pop_w - 4.0).max(bounds.min_x() + 2.0);
                    }
                    let pop_rect = Rect::from_xywh(px, py, pop_w, pop_h);
                    if pop_rect.is_finite_positive() {
                        *self.snippet_choice_bounds.lock() = Some(pop_rect);
                        *self.snippet_choice_window_start.lock() = win_start;
                        scene.push_finite_quad(
                            Quad::new(pop_rect)
                                .with_background(theme.widgets.suggest_bg)
                                .with_border_edges(theme.widgets.suggest_border, Edges::all(1.0))
                                .with_corner_radius(3.0),
                        );
                        for (row_idx, choice) in choices
                            .iter()
                            .skip(win_start)
                            .take(visible_n)
                            .enumerate()
                        {
                            let choice_idx = win_start + row_idx;
                            let ry = py + 2.0 + row_idx as f32 * row_h;
                            let rrect = Rect::from_xywh(px + 2.0, ry, pop_w - 4.0, row_h);
                            if choice_idx == selected {
                                scene.push_finite_quad(
                                    Quad::new(rrect)
                                        .with_background(theme.widgets.suggest_selected_bg)
                                        .with_corner_radius(2.0),
                                );
                            }
                            let fg = theme.editor_foreground;
                            let _ = push_label_glyph_runs(
                                scene,
                                choice,
                                Point::new(px + 8.0, ry + 2.0),
                                rrect,
                                font,
                                font.font_size,
                                fg,
                                choice_idx == selected,
                                false,
                                false,
                            );
                        }
                    } else {
                        *self.snippet_choice_bounds.lock() = None;
                        *self.snippet_choice_window_start.lock() = 0;
                    }
                } else {
                    *self.snippet_choice_bounds.lock() = None;
                    *self.snippet_choice_window_start.lock() = 0;
                }
            } else {
                *self.snippet_choice_bounds.lock() = None;
                *self.snippet_choice_window_start.lock() = 0;
            }
        } else {
            *self.snippet_choice_bounds.lock() = None;
            *self.snippet_choice_window_start.lock() = 0;
        }

        // 9. Right-click Context Menu overlay
        if self.context_menu.is_visible {
            self.context_menu.render(bounds, theme, font, scene);
        }

        // 10. High Contrast editor pane outline when configured
        theme.push_contrast_outline(scene, bounds, self.is_focused);
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        // Selection changes that do not edit text feed `cursorUndo`.
        let selections_before = self.cursor_state.selections.clone();
        let edits_before = self.undo_stack.past_len();
        let hist_before = self.selection_history.len();
        let redo_before = self.selection_redo_history.len();
        let revision_before = self.buffer.read().revision();
        if self.inline_message.is_some()
            && matches!(
                event,
                InputEvent::KeyDown(_)
                    | InputEvent::MouseDown(_)
                    | InputEvent::ScrollWheel(_)
                    | InputEvent::ImeCommit(_)
            )
        {
            self.inline_message = None;
        }
        let minimap_hover_before = self.minimap_state.hovered;
        let gutter_hover_before = self.gutter_hovered;
        if let InputEvent::MouseMove(mouse) = event {
            self.gutter_hovered = bounds.contains(mouse.position)
                && mouse.position.x < bounds.min_x() + *self.last_gutter_w.lock();
        }
        let mut result = self.handle_editor_event(event, bounds);
        // The minimap slider shows only while the pointer is over the minimap: repaint on change.
        if matches!(event, InputEvent::MouseMove(_))
            && (self.minimap_state.hovered != minimap_hover_before
                || self.gutter_hovered != gutter_hover_before)
        {
            result = EventResult::Consumed;
        }
        if self.is_read_only && is_edit_attempt(event) {
            // As VS Code's message for typing into a read-only editor.
            self.show_inline_message(READ_ONLY_EDIT_MESSAGE);
        }
        if matches!(event, InputEvent::KeyDown(_) | InputEvent::ImeCommit(_))
            && (self.cursor_state.selections != selections_before
                || self.buffer.read().revision() != revision_before)
        {
            self.reveal_primary_cursor();
        }
        if self.undo_stack.past_len() == edits_before
            && self.selection_history.len() == hist_before
            && self.selection_redo_history.len() == redo_before
            && self.cursor_state.selections != selections_before
            && !matches!(event, InputEvent::MouseMove(_))
        {
            self.push_selection_history(selections_before);
        }
        result
    }
}

/// Width of the vertical scrollbar, which the overview ruler shares.
const VERTICAL_SCROLLBAR_W: f32 = 12.0;

/// `editor.showFoldingControls`: when the fold arrows in the gutter show. Collapsed regions
/// always keep theirs unless it is `Never`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FoldingControls {
    Always,
    Never,
    #[default]
    Mouseover,
}

impl FoldingControls {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::Mouseover,
        }
    }
}

/// Shown at the cursor when typing or pasting into a read-only editor, as in VS Code.
pub const READ_ONLY_EDIT_MESSAGE: &str = "Cannot edit in read-only editor";

/// A key or IME commit that would change the text in an editable editor: typing, Enter, Tab,
/// Backspace, Delete, or paste / cut.
fn is_edit_attempt(event: &InputEvent) -> bool {
    match event {
        InputEvent::ImeCommit(text) => !text.is_empty(),
        InputEvent::KeyDown(key) => {
            let m = key.modifiers;
            match key.key {
                KeyCode::Char(c) if m.ctrl || m.meta => {
                    !m.alt && !m.shift && matches!(c.to_ascii_lowercase(), 'v' | 'x')
                }
                KeyCode::Char(_) => !m.alt,
                KeyCode::Enter | KeyCode::Tab | KeyCode::Backspace | KeyCode::Delete => {
                    !m.ctrl && !m.alt && !m.meta
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Characters that make up a word for the suggest widget: letters, digits and `_`, plus `-` in
/// CSS-like languages.
fn is_completion_word_char(lang: &str, ch: char) -> bool {
    ch.is_alphanumeric()
        || ch == '_'
        || (ch == '-' && matches!(lang, "css" | "scss" | "less"))
}

/// Draw VS Code's inline message box just above the cursor line (below it at the top edge).
fn render_inline_message(
    message: &str,
    anchor: Point,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    if !bounds.is_finite_positive() || !font.is_finite() {
        return;
    }
    let text_w = measure_label_width(message, font, font.font_size);
    let w = (text_w + 16.0).min((bounds.width() - 8.0).max(0.0));
    let h = font.line_height + 8.0;
    if w <= 0.0 {
        return;
    }
    let x = anchor
        .x
        .clamp(bounds.min_x() + 4.0, (bounds.max_x() - w - 4.0).max(bounds.min_x() + 4.0));
    let above = anchor.y - h - 2.0;
    let y = if above >= bounds.min_y() {
        above
    } else {
        anchor.y + font.line_height + 2.0
    };
    let rect = Rect::from_xywh(x, y, w, h);
    let colors = &theme.interactive;
    scene.push_finite_quad(
        Quad::new(rect)
            .with_background(colors.input_validation_info_bg)
            .with_border_edges(colors.input_validation_info_border, Edges::all(1.0)),
    );
    scene.push_finite_text(
        GlyphRun::new(
            message.to_string(),
            Point::new(x + 8.0, y + 4.0),
            Rect::from_xywh(x + 8.0, y + 4.0, (w - 16.0).max(0.0), font.line_height),
            colors.input_validation_info_fg,
            font.font_size,
        )
        .with_font_metrics(font),
    );
}

impl EditorView {
    fn lightbulb_x(&self, bounds: Rect, gutter_w: f32, line_idx: usize) -> f32 {
        if self.folding_model.is_foldable(line_idx) {
            bounds.min_x() + 16.0
        } else {
            bounds.min_x() + gutter_w - 16.0
        }
    }

    fn handle_editor_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let font = {
            let mut guard = self.last_render_bounds.lock();
            if let Some((_, f)) = guard.as_ref() {
                f.clone()
            } else {
                let default_font = FontMetrics::default_monospace();
                if bounds.is_finite_positive()
                    && matches!(
                        event,
                        InputEvent::ScrollWheel(_)
                            | InputEvent::MouseDown(_)
                            | InputEvent::MouseMove(_)
                    )
                {
                    *guard = Some((bounds, default_font.clone()));
                }
                default_font
            }
        };
        let gutter_w = self.gutter_width(&font);

        match event {
            InputEvent::MouseDown(mouse) => {
                self.hovered_diagnostic = None;
                self.hovered_selection_anchor = false;
                self.hover_position = None;
                self.pending_chord = None;
                if !bounds.is_finite_positive()
                    || !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    if self.context_menu.is_visible {
                        self.context_menu.close();
                    }
                    return EventResult::Ignored;
                }
                self.is_focused = true;
                self.cursor_blink_visible = true;

                // Click inside active LSP hover popover: activate clickable Markdown link or keep hover open
                if self.lsp_hover.is_some() && mouse.button == MouseButton::Left {
                    let hover_hit = {
                        let hs = self.hover_surface.lock();
                        if hs.last_bounds.is_some_and(|r| r.contains(mouse.position)) {
                            Some(hs.link_at(mouse.position).map(|h| h.url.clone()))
                        } else {
                            None
                        }
                    };
                    if let Some(maybe_url) = hover_hit {
                        if let Some(url) = maybe_url {
                            self.last_action = Some(EditorAction::OpenDocumentLink { target: url });
                        }
                        return EventResult::Consumed;
                    }
                }

                // Context menu overlay hit-testing / dismissal
                if self.context_menu.is_visible {
                    if let Some((_, action)) =
                        self.context_menu.hit_test_item(mouse.position, bounds)
                    {
                        self.context_menu.close();
                        self.execute_context_menu_action(action);
                        return EventResult::Consumed;
                    }
                    self.context_menu.close();
                    if mouse.button != MouseButton::Right {
                        return EventResult::Consumed;
                    }
                }

                let find_action = if self.find_replace.is_visible {
                    self.find_replace.hit_test_action(mouse.position, bounds, &font)
                } else {
                    None
                };
                if let Some(action) = find_action {
                    self.execute_find_replace_click_action(action);
                    return EventResult::Consumed;
                }

                // Signature Help overload prev/next click routing
                if self.signature_help.is_visible && self.signature_help.handle_event(event) {
                    return EventResult::Consumed;
                }

                // Live Snippet Choice Dropdown click selection
                if self
                    .snippet_session
                    .as_ref()
                    .is_some_and(|s| !s.finished && s.is_choice_dropdown_open())
                {
                    let maybe_choice_rect = *self.snippet_choice_bounds.lock();
                    if let Some(rect) = maybe_choice_rect {
                        if rect.contains(mouse.position) {
                            let win_start = *self.snippet_choice_window_start.lock();
                            let row_idx = ((mouse.position.y - rect.min_y() - 2.0) / 22.0)
                                .floor()
                                .max(0.0) as usize;
                            let _ = self.apply_snippet_choice(win_start.saturating_add(row_idx));
                            return EventResult::Consumed;
                        }
                    }
                }

                // Peek References/Implementations overlay interaction
                if self.peek_view.is_visible {
                    if let Some(outcome) = self.peek_view.handle_event(event, bounds, &font) {
                        if let Some(item) = outcome {
                            self.last_action = Some(EditorAction::PeekNavigate {
                                uri: item.uri,
                                range: item.range,
                            });
                        }
                        return EventResult::Consumed;
                    }
                }

                // Inline Rename input box outside click dismissal
                if self.rename_input.is_visible {
                    let inside = (*self.rename_input.last_bounds.lock())
                        .is_some_and(|r| r.contains(mouse.position));
                    if inside {
                        return EventResult::Consumed;
                    }
                    self.rename_input.close();
                }

                // Sticky Scroll pinned header click jumps to scope header line (LSP/AST/indentation)
                let over_minimap_for_sticky = self
                    .minimap_rect_with_gutter(bounds, gutter_w)
                    .is_some_and(|r| r.contains(mouse.position));
                if mouse.button == MouseButton::Left
                    && self.sticky_scroll_enabled
                    && !self.is_large_file()
                    && self.scroll_top >= 1.0
                    && !over_minimap_for_sticky
                {
                    let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                    let sticky_cfg = StickyScrollConfig {
                        enabled: self.sticky_scroll_enabled,
                        max_lines: self.sticky_scroll_max_lines,
                    };
                    let maybe_target = {
                        let buf = self.buffer.read();
                        self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                            let max_st = visual.total_rows().saturating_sub(1) as f32;
                            let clamped_st = if self.scroll_top.is_finite() {
                                self.scroll_top.clamp(0.0, max_st)
                            } else {
                                0.0
                            };
                            if clamped_st >= 1.0 {
                                let top_row = (clamped_st.floor() as usize)
                                    .min(visual.total_rows().saturating_sub(1));
                                let top_l = visual
                                    .segment_at(top_row, &buf)
                                    .map_or(0, |s| s.buffer_line);
                                let sticky_lines = self.sticky_scroll_model.compute_lines(
                                    &buf,
                                    top_l,
                                    &sticky_cfg,
                                    self.detected_language_id().as_deref(),
                                );
                                hit_test_sticky_scroll(mouse.position, &sticky_lines, bounds, &font)
                            } else {
                                None
                            }
                        })
                    };
                    if let Some(target_line) = maybe_target {
                        self.jump_to_position_and_unfold(Position::new(target_line, 0));
                        return EventResult::Consumed;
                    }
                }

                // Right-click opens context menu
                if mouse.button == MouseButton::Right {
                    self.autocomplete.hide();
                    self.is_selecting = false;
                    self.drag_mode = DragSelectionMode::None;
                    if mouse.position.x >= bounds.min_x() + gutter_w {
                        let target = self.point_to_buffer_pos(
                            mouse.position,
                            bounds,
                            gutter_w,
                            &font,
                            true,
                        );
                        let primary = self.cursor_state.primary().clone();
                        if primary.is_empty()
                            || target < primary.start()
                            || target > primary.end()
                        {
                            self.cursor_state.clear_secondary_cursors();
                            self.cursor_state.set_primary(target);
                        }
                    }
                    self.context_menu.open(mouse.position);
                    return EventResult::Consumed;
                }

                let scroll_top = if self.scroll_top.is_finite() {
                    self.scroll_top.max(0.0)
                } else {
                    0.0
                };
                let scroll_left = if self.scroll_left.is_finite() {
                    self.scroll_left.max(0.0)
                } else {
                    0.0
                };

                // Check click in autocomplete popover or documentation panel
                if self.autocomplete.is_visible {
                    let maybe_pop = *self.autocomplete.last_bounds.lock();
                    if let Some(pop_bounds) = maybe_pop {
                        if pop_bounds.contains(mouse.position) {
                            let item_idx = self.autocomplete.scroll_offset
                                + ((mouse.position.y - pop_bounds.min_y() - 2.0) / 24.0).floor().max(0.0) as usize;
                            if item_idx < self.autocomplete.filtered_items.len() {
                                self.autocomplete.selected_index = item_idx;
                                self.commit_autocomplete();
                            }
                            return EventResult::Consumed;
                        }
                    }
                    let maybe_doc = *self.autocomplete.last_doc_bounds.lock();
                    if let Some(doc_bounds) = maybe_doc {
                        if doc_bounds.contains(mouse.position) {
                            return EventResult::Consumed;
                        }
                    }
                    self.autocomplete.hide();
                }

                if let Some(mm_rect) = self.minimap_rect_with_gutter(bounds, gutter_w) {
                    if mm_rect.contains(mouse.position) {
                        self.minimap_dragging = true;
                        self.minimap_state.dragging = true;
                        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                        let next_scroll_top = {
                            let buf = self.buffer.read();
                            let line_count = buf.line_count();
                            self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                                let max_st = visual.total_rows().saturating_sub(1) as f32;
                                let clamped_scroll_top = scroll_top.clamp(0.0, max_st);
                                let buf_scroll =
                                    visual.visual_scroll_to_buffer_scroll(clamped_scroll_top);
                                let layout = minimap::MinimapLayout::compute(
                                    mm_rect,
                                    line_count,
                                    buf_scroll,
                                    bounds.height(),
                                    font.line_height,
                                );
                                visual
                                    .buffer_scroll_to_visual_scroll(
                                        layout.scroll_top_for_y(mouse.position.y),
                                    )
                                    .clamp(0.0, max_st)
                            })
                        };
                        self.scroll_target = None;
                        self.scroll_top = next_scroll_top;
                        return EventResult::Consumed;
                    }
                }

                // Vertical scrollbar track/thumb hit test
                if let Some(vtrack) = self.vertical_scrollbar_rect(bounds, gutter_w) {
                    if vtrack.contains(mouse.position) {
                        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                        let total_rows = {
                            let buf = self.buffer.read();
                            self.with_visual_layout(&buf, max_wrap_cols, |v| v.total_rows().max(1))
                        };
                        let max_st = total_rows.saturating_sub(1) as f32;
                        let thumb = self.vertical_thumb_rect(vtrack, total_rows, &font);
                        let grab_offset = if thumb.contains(mouse.position) {
                            mouse.position.y - thumb.min_y() - thumb.height() * 0.5
                        } else {
                            0.0
                        };
                        let travel = vtrack.height() - thumb.height();
                        let ratio = if travel > 1.0 {
                            ((mouse.position.y - grab_offset - vtrack.min_y() - thumb.height() * 0.5)
                                / travel)
                                .clamp(0.0, 1.0)
                        } else {
                            ((mouse.position.y - vtrack.min_y()) / vtrack.height().max(1.0))
                                .clamp(0.0, 1.0)
                        };
                        self.scroll_top = (ratio * max_st).clamp(0.0, max_st);
                        self.scrollbar_dragging = Some(ScrollbarDrag {
                            axis: ScrollbarAxis::Vertical,
                            grab_offset,
                        });
                        return EventResult::Consumed;
                    }
                }

                // Horizontal scrollbar track/thumb hit test
                if let Some((htrack, max_sl)) =
                    self.horizontal_scrollbar_rect_with_max_scroll(bounds, gutter_w, &font)
                {
                    if htrack.contains(mouse.position) {
                        let (_, code_right) = self.code_horizontal_span(bounds, gutter_w);
                        let visible_cols = ((code_right - (bounds.min_x() + gutter_w + 8.0))
                            .max(0.0)
                            / font.char_width.max(1.0))
                        .max(1.0);
                        let thumb = self.horizontal_thumb_rect(htrack, max_sl, visible_cols);
                        let grab_offset = if thumb.contains(mouse.position) {
                            mouse.position.x - thumb.min_x() - thumb.width() * 0.5
                        } else {
                            0.0
                        };
                        let travel = htrack.width() - thumb.width();
                        let ratio = if travel > 1.0 {
                            ((mouse.position.x - grab_offset - htrack.min_x() - thumb.width() * 0.5)
                                / travel)
                                .clamp(0.0, 1.0)
                        } else {
                            ((mouse.position.x - htrack.min_x()) / htrack.width().max(1.0))
                                .clamp(0.0, 1.0)
                        };
                        self.scroll_left = (ratio * max_sl).clamp(0.0, max_sl);
                        self.scrollbar_dragging = Some(ScrollbarDrag {
                            axis: ScrollbarAxis::Horizontal,
                            grab_offset,
                        });
                        return EventResult::Consumed;
                    }
                }

                if mouse.position.x >= bounds.min_x() + gutter_w {
                    let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                    let total_rows = {
                        let buf = self.buffer.read();
                        self.with_visual_layout(&buf, max_wrap_cols, |v| v.total_rows())
                    };
                    let max_st = total_rows.saturating_sub(1) as f32;
                    self.scroll_top = scroll_top.clamp(0.0, max_st);
                    self.scroll_left = scroll_left;

                    // Plain left click on an above-line ViewZone CodeLens executes its command
                    if mouse.button == MouseButton::Left
                        && !mouse.modifiers.ctrl
                        && !mouse.modifiers.alt
                        && !mouse.modifiers.meta
                        && (!self.code_lenses.is_empty() || !self.merge_code_lenses.is_empty())
                    {
                        let effective_lenses = self.effective_code_lenses();
                        let codelens_zones = compute_codelens_view_zones(&effective_lenses, &font);
                        if !codelens_zones.is_empty() {
                            let peek_zone_h = if self.peek_view.is_visible {
                                self.peek_view.view_zone_height(bounds, &font)
                            } else {
                                0.0
                            };
                            let (code_min_x, _) = self.code_horizontal_span(bounds, gutter_w);
                            let text_area_x = code_min_x + 8.0;
                            let eff_scroll_left = if matches!(
                                self.word_wrap,
                                WordWrapMode::On | WordWrapMode::Bounded
                            ) {
                                0.0
                            } else {
                                self.scroll_left
                            };
                            let hit_lens = {
                                let buf = self.buffer.read();
                                self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                                    let total = visual.total_rows().max(1);
                                    let start_row = (self.scroll_top.floor().max(0.0) as usize)
                                        .min(total - 1);
                                    let vis_rows = ((bounds.height() / font.line_height)
                                        .ceil()
                                        .max(1.0) as usize)
                                        .saturating_add(4);
                                    let end_row = start_row.saturating_add(vis_rows).min(total);
                                    let segs = visual.segments_in_range(start_row, end_row, &buf);
                                    let first_line = segs.first().map_or(0, |s| s.buffer_line);
                                    let scroll_base_y = self.view_zone_scroll_base_y(
                                        first_line,
                                        &codelens_zones,
                                        peek_zone_h,
                                    );
                                    for seg in &segs {
                                        if !seg.is_first_segment {
                                            continue;
                                        }
                                        if let Some(zone) = codelens_zones
                                            .iter()
                                            .find(|z| z.target_line == seg.buffer_line)
                                        {
                                            let extra_y = self.extra_view_zone_y_before_line(
                                                seg.buffer_line,
                                                &codelens_zones,
                                                peek_zone_h,
                                            ) - scroll_base_y;
                                            let line_y = bounds.min_y()
                                                + (seg.visual_row as f32 - self.scroll_top)
                                                    * font.line_height
                                                + extra_y;
                                            let zone_top_y = line_y - zone.height;
                                            let line_content = buf
                                                .get_line_content(seg.buffer_line)
                                                .unwrap_or_default();
                                            let leading_ws = line_content
                                                .bytes()
                                                .take_while(|&b| b == b' ' || b == b'\t')
                                                .count();
                                            let indent_px = font.line_prefix_width(
                                                &line_content,
                                                leading_ws,
                                                self.tab_size,
                                            );
                                            let indent_x = text_area_x
                                                - eff_scroll_left * font.char_width
                                                + indent_px;
                                            if let Some(lens) = hit_test_codelens_above_line(
                                                mouse.position,
                                                seg.buffer_line,
                                                zone_top_y,
                                                zone.height,
                                                indent_x,
                                                &effective_lenses,
                                                &font,
                                            ) {
                                                return Some(lens.clone());
                                            }
                                        }
                                    }
                                    None
                                })
                            };
                            if let Some(lens) = hit_lens {
                                if let Some(cmd) = &lens.command {
                                    self.last_action = Some(EditorAction::ExecuteCodeLens {
                                        command: cmd.clone(),
                                        arguments: lens.arguments.clone(),
                                    });
                                    return EventResult::Consumed;
                                }
                            }
                        }
                    }

                    let target = self.point_to_buffer_pos(
                        mouse.position,
                        bounds,
                        gutter_w,
                        &font,
                        true,
                    );

                    // With `editor.multiCursorModifier: ctrlCmd` the Ctrl and Alt gestures
                    // trade places.
                    let mut gesture = mouse.modifiers;
                    if self.multi_cursor_modifier_ctrl {
                        std::mem::swap(&mut gesture.ctrl, &mut gesture.alt);
                    }

                    // Ctrl+Click opens Document Link if under cursor, otherwise Go to Definition
                    if gesture.ctrl && !gesture.alt && !gesture.meta {
                        self.cursor_state.clear_secondary_cursors();
                        self.cursor_state.set_primary(target);
                        self.preferred_visual_col = None;
                        if let Some(link) = self
                            .document_links
                            .iter()
                            .find(|l| target >= l.range.start && target <= l.range.end)
                        {
                            self.last_action = Some(EditorAction::OpenDocumentLink {
                                target: link.target.clone(),
                            });
                        } else {
                            self.last_action = Some(EditorAction::GoToDefinition(target));
                        }
                        return EventResult::Consumed;
                    }

                    // Alt+Click adds or removes an independent cursor at the clicked position.
                    if gesture.alt && !gesture.ctrl && !gesture.shift && !gesture.meta {
                        self.preferred_visual_col = None;
                        self.column_select_anchor = None;
                        self.column_select_focus = None;
                        if let Some(existing_idx) = self
                            .cursor_state
                            .selections
                            .iter()
                            .position(|s| s.is_empty() && s.active == target)
                        {
                            if self.cursor_state.selections.len() > 1 {
                                self.cursor_state.selections.remove(existing_idx);
                            }
                        } else {
                            self.cursor_state.add_selection(Selection::cursor(target));
                            self.cursor_state.normalize_and_merge();
                        }
                        self.is_selecting = false;
                        self.drag_mode = DragSelectionMode::None;
                        return EventResult::Consumed;
                    }

                    // Determine single/double/triple click via click_count or rapid click proximity
                    let now = Instant::now();
                    let clicks = if mouse.click_count >= 2 {
                        mouse.click_count
                    } else if let (Some(prev_t), Some(prev_p)) =
                        (self.last_click_time, self.last_click_pos)
                    {
                        let dx = mouse.position.x - prev_p.x;
                        let dy = mouse.position.y - prev_p.y;
                        if now.duration_since(prev_t).as_millis() <= 450
                            && (dx * dx + dy * dy) <= 25.0
                        {
                            (self.consecutive_clicks + 1).min(3)
                        } else {
                            1
                        }
                    } else {
                        1
                    };
                    self.last_click_time = Some(now);
                    self.last_click_pos = Some(mouse.position);
                    self.consecutive_clicks = clicks;
                    self.preferred_visual_col = None;
                    self.column_select_anchor = None;
                    self.column_select_focus = None;

                    if clicks >= 3 {
                        let line_sel = self.whole_line_selection(target.line);
                        self.cursor_state.clear_secondary_cursors();
                        *self.cursor_state.primary_mut() = line_sel;
                        self.is_selecting = true;
                        self.drag_mode = DragSelectionMode::Line(target.line);
                    } else if clicks == 2 {
                        let (ws, we) = self.word_range_at(target);
                        self.cursor_state.clear_secondary_cursors();
                        *self.cursor_state.primary_mut() = Selection::new(ws, we);
                        self.is_selecting = true;
                        self.drag_mode = DragSelectionMode::Word(ws, we);
                    } else if (gesture.shift && gesture.alt)
                        || (self.column_selection
                            && !mouse.modifiers.shift
                            && !mouse.modifiers.ctrl
                            && !mouse.modifiers.alt
                            && !mouse.modifiers.meta)
                    {
                        // Shift+Alt drag, or any plain drag in Column Selection Mode.
                        self.cursor_state.clear_secondary_cursors();
                        self.cursor_state.set_primary(target);
                        self.is_selecting = true;
                        self.drag_mode = DragSelectionMode::Column(target);
                    } else if !mouse.modifiers.shift
                        && !mouse.modifiers.ctrl
                        && !mouse.modifiers.alt
                        && !mouse.modifiers.meta
                        && mouse.button == MouseButton::Left
                        && !self.is_read_only
                        && self.cursor_state.selections.len() == 1
                        && !self.cursor_state.primary().is_empty()
                        && target >= self.cursor_state.primary().start()
                        && target <= self.cursor_state.primary().end()
                    {
                        let source = self.cursor_state.primary().clone();
                        self.is_selecting = true;
                        self.drag_mode = DragSelectionMode::DragText {
                            source,
                            drop_target: target,
                            moved: false,
                        };
                    } else {
                        if mouse.modifiers.shift {
                            self.cursor_state.primary_mut().active = target;
                        } else {
                            self.cursor_state.clear_secondary_cursors();
                            self.cursor_state.set_primary(target);
                        }
                        self.is_selecting = true;
                        self.drag_mode = DragSelectionMode::Char;
                    }
                    EventResult::Consumed
                } else {
                    self.is_selecting = false;
                    self.drag_mode = DragSelectionMode::None;
                    self.preferred_visual_col = None;
                    // Click in gutter: fold chevron on right edge, or breakpoint/line select on left margin
                    // Uses the same ViewZone-aware vertical hit-test as `point_to_buffer_pos`.
                    let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                    let (line_idx, line_len, clamped_scroll_top) = {
                        let buf = self.buffer.read();
                        let (seg_opt, clamped_st) = self.visual_segment_at_y(
                            mouse.position.y,
                            bounds,
                            &font,
                            &buf,
                            max_wrap_cols,
                        );
                        let idx = seg_opt.map_or(0, |s| s.buffer_line);
                        let len = buf
                            .get_line_content(idx)
                            .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                        (idx, len, clamped_st)
                    };
                    self.scroll_top = clamped_scroll_top;

                    if mouse.position.x >= bounds.min_x() + gutter_w - 16.0
                        && self.folding_model.is_foldable(line_idx)
                    {
                        if let Some(collapsed) = self.folding_model.toggle_fold(line_idx) {
                            self.bump_folding_layout_epoch();
                            self.last_gutter_action = Some(EditorGutterAction::FoldToggled {
                                line: line_idx,
                                collapsed,
                            });
                            if collapsed {
                                self.clamp_cursors_to_visible();
                            }
                            let buf = self.buffer.read();
                            let max_st = self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                                visual.total_rows().saturating_sub(1) as f32
                            });
                            self.scroll_top = if self.scroll_top.is_finite() {
                                self.scroll_top.clamp(0.0, max_st)
                            } else {
                                0.0
                            };
                        }
                        return EventResult::Consumed;
                    }

                    // Quick Fix lightbulb click in gutter triggers QuickFix action.
                    if self.has_quick_fix_on_line(line_idx) {
                        let bulb_x = self.lightbulb_x(bounds, gutter_w, line_idx);
                        if mouse.position.x >= bulb_x - 2.0 && mouse.position.x <= bulb_x + 14.0 {
                            self.trigger_quick_fix(Position::new(line_idx, 0));
                            return EventResult::Consumed;
                        }
                    }

                    let line_1based = line_idx + 1;
                    let added = self.toggle_breakpoint(line_1based);
                    self.last_gutter_action = Some(EditorGutterAction::BreakpointToggled {
                        line: line_1based,
                        added,
                    });
                    self.cursor_state.clear_secondary_cursors();
                    self.cursor_state.primary_mut().anchor = Position::new(line_idx, 0);
                    self.cursor_state.primary_mut().active = Position::new(line_idx, line_len);
                    EventResult::Consumed
                }
            }
            InputEvent::ScrollWheel(scroll) => {
                // Scroll inside Peek View reference list when pointer hovers over Peek View
                if self.peek_view.is_visible
                    && scroll.position.x.is_finite()
                    && scroll.position.y.is_finite()
                    && (*self.peek_view.last_bounds.lock())
                        .is_some_and(|r| r.contains(scroll.position))
                {
                    if scroll.delta_y.is_finite() && scroll.delta_y != 0.0 {
                        if scroll.delta_y < 0.0 {
                            self.peek_view.scroll_offset = (self.peek_view.scroll_offset + 1)
                                .min(self.peek_view.items.len().saturating_sub(1));
                        } else {
                            self.peek_view.scroll_offset =
                                self.peek_view.scroll_offset.saturating_sub(1);
                        }
                    }
                    return EventResult::Consumed;
                }
                // Scroll inside active LSP Markdown hover card when pointer hovers over it
                if self.lsp_hover.is_some()
                    && scroll.position.x.is_finite()
                    && scroll.position.y.is_finite()
                {
                    let mut hs = self.hover_surface.lock();
                    if hs.last_bounds.is_some_and(|r| r.contains(scroll.position))
                        && hs.last_result.max_scroll > 0.0
                    {
                        let delta = if scroll.delta_y.is_finite() {
                            -scroll.delta_y
                        } else {
                            0.0
                        };
                        hs.scroll_by(delta);
                        return EventResult::Consumed;
                    }
                }
                self.hovered_selection_anchor = false;
                self.handle_scroll_xy_with_font(
                    scroll.delta_x,
                    scroll.delta_y,
                    scroll.modifiers.shift,
                    bounds,
                    &font,
                );
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                self.hovered_diagnostic = None;
                self.hovered_selection_anchor = false;
                self.hover_position = None;
                if !self.is_focused {
                    return EventResult::Ignored;
                }
                self.cursor_blink_visible = true;

                // Route keys to context menu overlay when open
                if self.context_menu.is_visible {
                    match &key.key {
                        KeyCode::Escape => {
                            self.context_menu.close();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            self.context_menu.select_next();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp => {
                            self.context_menu.select_prev();
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter => {
                            let chosen = self
                                .context_menu
                                .selected_index
                                .and_then(|idx| self.context_menu.items.get(idx))
                                .map(|item| item.action);
                            self.context_menu.close();
                            if let Some(action) = chosen {
                                self.execute_context_menu_action(action);
                            }
                            return EventResult::Consumed;
                        }
                        _ => {
                            self.context_menu.close();
                        }
                    }
                }

                // Inline Rename input routing when visible
                if self.rename_input.is_visible {
                    if let Some(outcome) = self.rename_input.handle_key(key) {
                        if let Some((position, new_name, preview)) = outcome {
                            self.last_action = Some(EditorAction::RenameConfirm {
                                position,
                                new_name,
                                preview,
                            });
                        }
                        return EventResult::Consumed;
                    }
                }

                // Peek View keyboard routing when visible
                if self.peek_view.is_visible {
                    if let Some(outcome) = self.peek_view.handle_event(event, bounds, &font) {
                        if let Some(item) = outcome {
                            self.last_action = Some(EditorAction::PeekNavigate {
                                uri: item.uri,
                                range: item.range,
                            });
                        }
                        return EventResult::Consumed;
                    }
                }

                // F2 Rename Symbol
                if key.key == KeyCode::F2
                    && !key.modifiers.ctrl
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                    && !key.modifiers.shift
                {
                    self.last_action = Some(EditorAction::StartRename(self.primary_position()));
                    return EventResult::Consumed;
                }

                // Shift+F12 Peek References
                if key.key == KeyCode::F12
                    && key.modifiers.shift
                    && !key.modifiers.ctrl
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                {
                    self.last_action = Some(EditorAction::PeekReferences(self.primary_position()));
                    return EventResult::Consumed;
                }

                // Ctrl+F12 Go to Implementation
                if key.key == KeyCode::F12
                    && key.modifiers.ctrl
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                    && !key.modifiers.shift
                {
                    self.last_action =
                        Some(EditorAction::GoToImplementation(self.primary_position()));
                    return EventResult::Consumed;
                }

                // Ctrl+Shift+Space Trigger Signature Help
                if key.key == KeyCode::Space
                    && key.modifiers.ctrl
                    && key.modifiers.shift
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                {
                    self.last_action =
                        Some(EditorAction::TriggerSignatureHelp(self.primary_position()));
                    return EventResult::Consumed;
                }

                // Shift+Alt+H Call Hierarchy
                if key.modifiers.shift
                    && key.modifiers.alt
                    && !key.modifiers.ctrl
                    && !key.modifiers.meta
                    && matches!(key.key, KeyCode::Char('h') | KeyCode::Char('H'))
                {
                    self.last_action =
                        Some(EditorAction::ShowCallHierarchy(self.primary_position()));
                    return EventResult::Consumed;
                }

                // F12 Go to Definition hook
                if key.key == KeyCode::F12
                    && !key.modifiers.ctrl
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                    && !key.modifiers.shift
                {
                    self.last_action = Some(EditorAction::GoToDefinition(self.primary_position()));
                    return EventResult::Consumed;
                }

                // Handle pending chords (`Ctrl+K Ctrl+D`, `Ctrl+K Ctrl+F`) before single-key shortcuts like `Ctrl+F`.
                if let Some(chord) = self.pending_chord.take() {
                    match chord {
                        PendingChord::CtrlK => {
                            if !key.modifiers.alt && !key.modifiers.meta {
                                match key.key {
                                    KeyCode::Char(c) if c.eq_ignore_ascii_case(&'d') => {
                                        self.move_selection_to_next_find_match();
                                        return EventResult::Consumed;
                                    }
                                    KeyCode::Char(c) if c.eq_ignore_ascii_case(&'f') => {
                                        self.request_format_selection();
                                        return EventResult::Consumed;
                                    }
                                    KeyCode::Escape => return EventResult::Consumed,
                                    _ => {}
                                }
                            }
                        }
                    }
                }

                // Direct Find/Replace shortcuts (when not intercepted by WorkbenchWindow keybindings)
                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta && !key.modifiers.shift {
                    if key.key == KeyCode::Char('f') {
                        self.open_find();
                        return EventResult::Consumed;
                    } else if key.key == KeyCode::Char('h') {
                        self.open_replace();
                        return EventResult::Consumed;
                    }
                }

                // Route keys to Find & Replace widget when visible (full `FindInputState`,
                // `Alt+L` Find in Selection, `Alt+P` Preserve Case, `Alt+Enter` Select All,
                // `Ctrl+Enter` multiline input, history `Up`/`Down`/`Alt+Up`/`Alt+Down`, `F3`).
                if self.find_replace.is_visible {
                    if key.key == KeyCode::F3
                        && !key.modifiers.ctrl
                        && !key.modifiers.alt
                        && !key.modifiers.meta
                    {
                        if key.modifiers.shift {
                            self.find_prev();
                        } else {
                            self.find_next();
                        }
                        return EventResult::Consumed;
                    }
                    let outcome = self.find_replace.handle_key_event(key);
                    if let Some(action) = outcome.action {
                        match action {
                            FindReplaceAction::Close => {
                                self.is_focused = true;
                            }
                            FindReplaceAction::FindInSelection => {
                                if self.find_replace.find_in_selection {
                                    if let Some(scope) = self.resolve_find_selection_scope() {
                                        self.find_replace.set_find_in_selection(true, Some(scope));
                                    }
                                } else {
                                    self.find_replace.set_find_in_selection(false, None);
                                }
                            }
                            FindReplaceAction::NextMatch => {
                                self.find_next();
                            }
                            FindReplaceAction::PrevMatch => {
                                self.find_prev();
                            }
                            FindReplaceAction::ReplaceOne => {
                                self.replace_current();
                            }
                            FindReplaceAction::ReplaceAll => {
                                self.replace_all();
                            }
                            FindReplaceAction::SelectAllMatches => {
                                self.select_all_find_matches();
                            }
                            _ => {}
                        }
                    }
                    if outcome.query_changed {
                        let jump = !matches!(outcome.action, Some(FindReplaceAction::FindInSelection));
                        self.recompute_find_matches(jump);
                    }
                    if outcome.consumed {
                        return EventResult::Consumed;
                    }
                }

                // Multi-cursor, navigation & folding direct keybindings
                if key.modifiers.ctrl
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                    && !key.modifiers.shift
                {
                    match key.key {
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'k') => {
                            self.pending_chord = Some(PendingChord::CtrlK);
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'d') => {
                            self.add_selection_to_next_find_match();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'l') => {
                            self.select_line();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'u') => {
                            self.cursor_undo();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'j') => {
                            self.join_lines();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'t') => {
                            self.transpose_characters();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('.') => {
                            let pos = self.primary_position();
                            self.trigger_quick_fix(pos);
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter => {
                            self.insert_line_below();
                            return EventResult::Consumed;
                        }
                        KeyCode::Backspace => {
                            self.delete_word_left();
                            return EventResult::Consumed;
                        }
                        KeyCode::Delete => {
                            self.delete_word_right();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp => {
                            self.scroll_viewport_lines(-1.0);
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            self.scroll_viewport_lines(1.0);
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                // Ctrl+ArrowLeft/Right (word motion) and Ctrl+Home/End (document bounds)
                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                    match key.key {
                        KeyCode::ArrowLeft => {
                            self.move_cursor_word_left(key.modifiers.shift);
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowRight => {
                            self.move_cursor_word_right(key.modifiers.shift);
                            return EventResult::Consumed;
                        }
                        KeyCode::Home => {
                            self.move_cursor_document_start(key.modifiers.shift);
                            return EventResult::Consumed;
                        }
                        KeyCode::End => {
                            self.move_cursor_document_end(key.modifiers.shift);
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                // Ctrl+Shift+Alt+Arrows/PageUp/PageDown: visual-column box selection, and plain
                // Shift+Arrows in Column Selection Mode.
                let column_keys = (key.modifiers.ctrl && key.modifiers.alt)
                    || (self.column_selection && !key.modifiers.ctrl && !key.modifiers.alt);
                if column_keys && key.modifiers.shift && !key.modifiers.meta {
                    match key.key {
                        KeyCode::ArrowUp => {
                            self.column_select_up();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            self.column_select_down();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowLeft => {
                            self.column_select_left();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowRight => {
                            self.column_select_right();
                            return EventResult::Consumed;
                        }
                        KeyCode::PageUp => {
                            self.column_select_page_up();
                            return EventResult::Consumed;
                        }
                        KeyCode::PageDown => {
                            self.column_select_page_down();
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                if key.modifiers.ctrl && key.modifiers.alt && !key.modifiers.meta && !key.modifiers.shift {
                    if key.key == KeyCode::ArrowUp {
                        self.insert_cursor_above();
                        return EventResult::Consumed;
                    } else if key.key == KeyCode::ArrowDown {
                        self.insert_cursor_below();
                        return EventResult::Consumed;
                    }
                }
                if key.modifiers.ctrl && key.modifiers.shift && !key.modifiers.alt && !key.modifiers.meta {
                    match key.key {
                        KeyCode::Char('[') | KeyCode::Char('{') => {
                            self.fold_at_cursor();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(']') | KeyCode::Char('}') => {
                            self.unfold_at_cursor();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('/') => {
                            self.toggle_block_comment();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('\\') | KeyCode::Char('|') => {
                            self.jump_to_matching_bracket();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'k') => {
                            self.delete_lines();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'l') => {
                            self.select_highlights();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'u') => {
                            self.cursor_redo();
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter => {
                            self.insert_line_above();
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                // Shift+Alt+A block comment; Shift+Alt+I add cursors to line ends
                if key.modifiers.shift && key.modifiers.alt && !key.modifiers.ctrl && !key.modifiers.meta {
                    match key.key {
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'a') => {
                            self.toggle_block_comment();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'i') => {
                            self.add_cursors_to_line_ends();
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // Clipboard & Comment shortcuts: Ctrl+C / Ctrl+X / Ctrl+V / Ctrl+/
                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta && !key.modifiers.shift {
                    match key.key {
                        KeyCode::Char('c') => {
                            self.copy();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('x') => {
                            self.cut();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('v') => {
                            self.paste();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('/') => {
                            self.toggle_line_comment();
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // Alt+Up/Down move line/block; Shift+Alt+Up/Down duplicate line/block
                if key.modifiers.alt && !key.modifiers.ctrl && !key.modifiers.meta {
                    if key.key == KeyCode::ArrowUp {
                        if key.modifiers.shift {
                            self.duplicate_lines_up();
                        } else {
                            self.move_lines_up();
                        }
                        return EventResult::Consumed;
                    } else if key.key == KeyCode::ArrowDown {
                        if key.modifiers.shift {
                            self.duplicate_lines_down();
                        } else {
                            self.move_lines_down();
                        }
                        return EventResult::Consumed;
                    }
                }

                // Check manual trigger suggest keybinding: Ctrl+Space
                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta && key.key == KeyCode::Space {
                    self.trigger_suggest(None);
                    return EventResult::Consumed;
                }

                // Check undo / redo / select-all key combinations
                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                    if key.key == KeyCode::Char('z') && !key.modifiers.shift {
                        self.undo();
                        return EventResult::Consumed;
                    } else if key.key == KeyCode::Char('y')
                        || (key.key == KeyCode::Char('z') && key.modifiers.shift)
                    {
                        self.redo();
                        return EventResult::Consumed;
                    } else if key.key == KeyCode::Char('a') && !key.modifiers.shift {
                        self.select_all();
                        return EventResult::Consumed;
                    }
                }

                // Intercept autocomplete controls when suggestion popup is active
                if self.autocomplete.is_visible {
                    match &key.key {
                        KeyCode::ArrowUp => {
                            self.autocomplete.select_prev();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            self.autocomplete.select_next();
                            return EventResult::Consumed;
                        }
                        KeyCode::Tab | KeyCode::Enter => {
                            if self.commit_autocomplete() {
                                return EventResult::Consumed;
                            }
                        }
                        KeyCode::Escape => {
                            self.autocomplete.hide();
                            return EventResult::Consumed;
                        }
                        KeyCode::Backspace => {
                            self.delete_backwards();
                            let new_pos = self.primary_position();
                            let trigger_pos = self.autocomplete.trigger_position;
                            if new_pos.line != trigger_pos.line || new_pos.column < trigger_pos.column {
                                self.autocomplete.hide();
                            } else {
                                let buf = self.buffer.read();
                                if let Some(content) = buf.get_line_content(new_pos.line) {
                                    let mut prefix = String::new();
                                    let mut utf16_count = 0;
                                    for ch in content.chars() {
                                        let ch_utf16 = ch.len_utf16();
                                        if utf16_count >= trigger_pos.column && utf16_count < new_pos.column {
                                            prefix.push(ch);
                                        }
                                        utf16_count += ch_utf16;
                                    }
                                    self.autocomplete.update_filter(&prefix);
                                }
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::Char(c)
                            if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta =>
                        {
                            let s = match &key.text {
                                Some(txt) if !txt.is_empty() => txt.clone(),
                                _ => {
                                    let ch = if key.modifiers.shift {
                                        c.to_ascii_uppercase()
                                    } else {
                                        *c
                                    };
                                    ch.to_string()
                                }
                            };
                            let first_ch = s.chars().next().unwrap_or(*c);
                            if self.autocomplete.is_commit_character(first_ch)
                                && self.commit_autocomplete_with_char(first_ch)
                            {
                                return EventResult::Consumed;
                            }
                            self.insert_text(&s);

                            if first_ch == '.' || first_ch == ':' || first_ch == '/' {
                                self.trigger_suggest(Some(first_ch));
                            } else {
                                let new_pos = self.primary_position();
                                let trigger_pos = self.autocomplete.trigger_position;
                                let buf = self.buffer.read();
                                if let Some(content) = buf.get_line_content(new_pos.line) {
                                    let mut prefix = String::new();
                                    let mut utf16_count = 0;
                                    for ch in content.chars() {
                                        let ch_utf16 = ch.len_utf16();
                                        if utf16_count >= trigger_pos.column && utf16_count < new_pos.column {
                                            prefix.push(ch);
                                        }
                                        utf16_count += ch_utf16;
                                    }
                                    self.autocomplete.update_filter(&prefix);
                                }
                            }
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // Live Snippet Choice Dropdown keyboard routing (`Up`/`Down`/`Enter`/`Escape`)
                if self
                    .snippet_session
                    .as_ref()
                    .is_some_and(|s| !s.finished && s.is_choice_dropdown_open())
                {
                    match &key.key {
                        KeyCode::ArrowDown => {
                            if let Some(sess) = self.snippet_session.as_mut() {
                                sess.select_next_choice();
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp => {
                            if let Some(sess) = self.snippet_session.as_mut() {
                                sess.select_prev_choice();
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter
                            if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta =>
                        {
                            let choice_idx = self
                                .snippet_session
                                .as_ref()
                                .and_then(|s| s.active_group_ref())
                                .map_or(0, |g| g.current_choice);
                            let _ = self.apply_snippet_choice(choice_idx);
                            return EventResult::Consumed;
                        }
                        KeyCode::Escape => {
                            if let Some(sess) = self.snippet_session.as_mut() {
                                sess.choice_dropdown_open = false;
                            }
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // Signature Help overload cycling (`Up`/`Down`/`PageUp`/`PageDown` when > 1 overload)
                if self.signature_help.is_visible && self.signature_help.handle_key(key) {
                    return EventResult::Consumed;
                }

                match &key.key {
                    KeyCode::ArrowLeft => {
                        self.move_cursor_left(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowRight => {
                        self.move_cursor_right(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        self.move_cursor_up(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowDown => {
                        self.move_cursor_down(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::Home => {
                        self.move_cursor_home(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::End => {
                        self.move_cursor_end(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::PageUp => {
                        self.move_cursor_page_up(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::PageDown => {
                        self.move_cursor_page_down(key.modifiers.shift);
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        self.delete_backwards();
                        EventResult::Consumed
                    }
                    KeyCode::Delete => {
                        self.delete_forwards();
                        EventResult::Consumed
                    }
                    KeyCode::Enter => {
                        self.handle_enter_with_language_config();
                        EventResult::Consumed
                    }
                    KeyCode::Tab if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                        if self.tab_focus_mode {
                            return EventResult::Ignored;
                        }
                        if let Some(choice_idx) = self
                            .snippet_session
                            .as_ref()
                            .filter(|s| !s.finished && s.is_choice_dropdown_open())
                            .and_then(|s| s.active_group_ref())
                            .map(|g| g.current_choice)
                        {
                            let _ = self.apply_snippet_choice(choice_idx);
                        }
                        if let Some(sess) = self.snippet_session.as_mut() {
                            if !sess.finished {
                                let moved = if key.modifiers.shift {
                                    sess.prev_tabstop()
                                } else {
                                    sess.advance_tabstop()
                                };
                                if moved {
                                    self.select_active_snippet_tabstop();
                                } else {
                                    self.snippet_session = None;
                                }
                                return EventResult::Consumed;
                            }
                        }
                        if key.modifiers.shift {
                            self.outdent_selection();
                        } else {
                            self.indent_selection();
                        }
                        EventResult::Consumed
                    }
                    KeyCode::Space if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                        self.handle_char_input_with_brackets(" ");
                        EventResult::Consumed
                    }
                    KeyCode::Char(c) if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta => {
                        let s = match &key.text {
                            Some(txt) if !txt.is_empty() => txt.clone(),
                            _ => {
                                let ch = if key.modifiers.shift {
                                    c.to_ascii_uppercase()
                                } else {
                                    *c
                                };
                                ch.to_string()
                            }
                        };
                        self.handle_char_input_with_brackets(&s);
                        if s == "." || s == ":" || s == "/" {
                            self.trigger_suggest(s.chars().next());
                        } else if self.quick_suggestions_enabled
                            && s.chars().next().is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
                        {
                            let _ = self.maybe_trigger_quick_suggest();
                        }
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        if self.autocomplete.is_visible {
                            self.autocomplete.hide();
                            EventResult::Consumed
                        } else if self.signature_help.is_visible {
                            self.signature_help.hide();
                            EventResult::Consumed
                        } else if self.snippet_session.as_ref().is_some_and(|s| !s.finished) {
                            self.snippet_session = None;
                            EventResult::Consumed
                        } else if self.cancel_selection_anchor() {
                            EventResult::Consumed
                        } else if self.cursor_state.has_multiple_cursors() {
                            self.cursor_state.clear_secondary_cursors();
                            EventResult::Consumed
                        } else if !self.cursor_state.primary().is_empty() {
                            let active = self.cursor_state.primary().active;
                            self.cursor_state.set_primary(active);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    _ => {
                        if let Some(txt) = &key.text {
                            self.handle_char_input_with_brackets(txt);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                }
            }
            InputEvent::MouseMove(mouse) => {
                if !bounds.is_finite_positive()
                    || !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                {
                    self.minimap_dragging = false;
                    self.scrollbar_dragging = None;
                    self.is_selecting = false;
                    self.drag_mode = DragSelectionMode::None;
                    self.hover_request_position = None;
                    if self.hovered_diagnostic.is_some() || self.hovered_selection_anchor {
                        self.hovered_diagnostic = None;
                        self.hovered_selection_anchor = false;
                        self.hover_position = None;
                        return EventResult::Consumed;
                    }
                    return EventResult::Ignored;
                }

                // Update minimap autohide (`Mouseover`) hover state
                let mm_hover_zone = self.minimap_hover_zone_with_gutter(bounds, gutter_w);
                let _ = self
                    .minimap_state
                    .update_hover(mouse.position, mm_hover_zone);

                // Clamp stale scroll_top before drag/hover hit-testing
                if self.scrollbar_dragging.is_none() && !self.minimap_dragging {
                    let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                    let max_st = {
                        let buf = self.buffer.read();
                        self.with_visual_layout(&buf, max_wrap_cols, |v| {
                            v.total_rows().saturating_sub(1) as f32
                        })
                    };
                    self.scroll_top = if self.scroll_top.is_finite() {
                        self.scroll_top.clamp(0.0, max_st)
                    } else {
                        0.0
                    };
                }

                // Update Sticky Scroll hovered header row index
                if self.sticky_scroll_enabled && !self.is_large_file() && self.scroll_top >= 1.0 {
                    let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                    let sticky_cfg = StickyScrollConfig {
                        enabled: self.sticky_scroll_enabled,
                        max_lines: self.sticky_scroll_max_lines,
                    };
                    let hovered = {
                        let buf = self.buffer.read();
                        self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                            let top_row = (self.scroll_top.floor().max(0.0) as usize)
                                .min(visual.total_rows().saturating_sub(1));
                            let top_l = visual
                                .segment_at(top_row, &buf)
                                .map_or(0, |s| s.buffer_line);
                            let sticky_lines = self.sticky_scroll_model.compute_lines(
                                &buf,
                                top_l,
                                &sticky_cfg,
                                self.detected_language_id().as_deref(),
                            );
                            if !sticky_lines.is_empty()
                                && mouse.position.x >= bounds.min_x()
                                && mouse.position.x <= bounds.max_x()
                                && mouse.position.y >= bounds.min_y()
                            {
                                let rel_y = mouse.position.y - bounds.min_y();
                                let idx = (rel_y / font.line_height.max(1.0)).floor() as usize;
                                (idx < sticky_lines.len()).then_some(idx)
                            } else {
                                None
                            }
                        })
                    };
                    self.sticky_scroll_model.hovered_index = hovered;
                } else {
                    self.sticky_scroll_model.hovered_index = None;
                }

                // Active vertical/horizontal scrollbar drag
                if let Some(drag) = self.scrollbar_dragging {
                    match drag.axis {
                        ScrollbarAxis::Vertical => {
                            if let Some(vtrack) = self.vertical_scrollbar_rect(bounds, gutter_w) {
                                let max_wrap_cols =
                                    self.effective_wrap_columns(bounds, gutter_w, &font);
                                let total_rows = {
                                    let buf = self.buffer.read();
                                    self.with_visual_layout(&buf, max_wrap_cols, |v| {
                                        v.total_rows().max(1)
                                    })
                                };
                                let max_st = total_rows.saturating_sub(1) as f32;
                                let thumb = self.vertical_thumb_rect(vtrack, total_rows, &font);
                                let travel = vtrack.height() - thumb.height();
                                let ratio = if travel > 1.0 {
                                    ((mouse.position.y
                                        - drag.grab_offset
                                        - vtrack.min_y()
                                        - thumb.height() * 0.5)
                                        / travel)
                                        .clamp(0.0, 1.0)
                                } else {
                                    ((mouse.position.y - vtrack.min_y()) / vtrack.height().max(1.0))
                                        .clamp(0.0, 1.0)
                                };
                                self.scroll_target = None;
                                self.scroll_top = (ratio * max_st).clamp(0.0, max_st);
                                return EventResult::Consumed;
                            } else {
                                self.scrollbar_dragging = None;
                            }
                        }
                        ScrollbarAxis::Horizontal => {
                            if let Some((htrack, max_sl)) = self
                                .horizontal_scrollbar_rect_with_max_scroll(bounds, gutter_w, &font)
                            {
                                let mm_rect = self.minimap_rect_with_gutter(bounds, gutter_w);
                                let code_right =
                                    mm_rect.map_or(bounds.max_x(), |mm| mm.min_x());
                                let visible_cols = ((code_right - (bounds.min_x() + gutter_w + 8.0))
                                    .max(0.0)
                                    / font.char_width.max(1.0))
                                .max(1.0);
                                let thumb =
                                    self.horizontal_thumb_rect(htrack, max_sl, visible_cols);
                                let travel = htrack.width() - thumb.width();
                                let ratio = if travel > 1.0 {
                                    ((mouse.position.x
                                        - drag.grab_offset
                                        - htrack.min_x()
                                        - thumb.width() * 0.5)
                                        / travel)
                                        .clamp(0.0, 1.0)
                                } else {
                                    ((mouse.position.x - htrack.min_x()) / htrack.width().max(1.0))
                                        .clamp(0.0, 1.0)
                                };
                                self.scroll_left = (ratio * max_sl).clamp(0.0, max_sl);
                                return EventResult::Consumed;
                            } else {
                                self.scrollbar_dragging = None;
                            }
                        }
                    }
                }

                if self.minimap_dragging {
                    if let Some(mm_rect) = self.minimap_rect_with_gutter(bounds, gutter_w) {
                        let max_wrap_cols = self.effective_wrap_columns(bounds, gutter_w, &font);
                        let next_st = {
                            let buf = self.buffer.read();
                            let line_count = buf.line_count();
                            self.with_visual_layout(&buf, max_wrap_cols, |visual| {
                                let max_st = visual.total_rows().saturating_sub(1) as f32;
                                let clamped_st = if self.scroll_top.is_finite() {
                                    self.scroll_top.clamp(0.0, max_st)
                                } else {
                                    0.0
                                };
                                let buf_scroll = visual.visual_scroll_to_buffer_scroll(clamped_st);
                                let layout = minimap::MinimapLayout::compute(
                                    mm_rect,
                                    line_count,
                                    buf_scroll,
                                    bounds.height(),
                                    font.line_height,
                                );
                                visual
                                    .buffer_scroll_to_visual_scroll(
                                        layout.scroll_top_for_y(mouse.position.y),
                                    )
                                    .clamp(0.0, max_st)
                            })
                        };
                        self.scroll_target = None;
                        self.scroll_top = next_st;
                        return EventResult::Consumed;
                    } else {
                        self.minimap_dragging = false;
                        self.minimap_state.dragging = false;
                    }
                }

                // Active mouse drag selection (forward & backward)
                if self.is_selecting {
                    let clamped_pt = Point::new(
                        mouse.position.x.max(bounds.min_x() + gutter_w + 8.0),
                        mouse.position.y.clamp(bounds.min_y(), bounds.max_y()),
                    );
                    let target =
                        self.point_to_buffer_pos(clamped_pt, bounds, gutter_w, &font, true);
                    match self.drag_mode.clone() {
                        DragSelectionMode::Column(anchor) => {
                            self.select_column(anchor, target);
                        }
                        DragSelectionMode::Char | DragSelectionMode::None => {
                            self.cursor_state.primary_mut().active = target;
                        }
                        DragSelectionMode::Word(aw_s, aw_e) => {
                            let (ws, we) = self.word_range_at(target);
                            if target >= aw_s {
                                *self.cursor_state.primary_mut() = Selection::new(aw_s, we);
                            } else {
                                *self.cursor_state.primary_mut() = Selection::new(aw_e, ws);
                            }
                        }
                        DragSelectionMode::Line(anchor_line) => {
                            let anchor_sel = self.whole_line_selection(anchor_line);
                            let target_sel = self.whole_line_selection(target.line);
                            if target.line >= anchor_line {
                                *self.cursor_state.primary_mut() =
                                    Selection::new(anchor_sel.anchor, target_sel.active);
                            } else {
                                *self.cursor_state.primary_mut() =
                                    Selection::new(anchor_sel.active, target_sel.anchor);
                            }
                        }
                        DragSelectionMode::DragText {
                            source,
                            drop_target,
                            moved,
                        } => {
                            let now_moved = moved || target != drop_target;
                            self.drag_mode = DragSelectionMode::DragText {
                                source,
                                drop_target: target,
                                moved: now_moved,
                            };
                        }
                    }
                    self.preferred_visual_col = None;
                    return EventResult::Consumed;
                }

                if !bounds.contains(mouse.position) {
                    self.hover_request_position = None;
                    if self.hovered_diagnostic.is_some() || self.hovered_selection_anchor {
                        self.hovered_diagnostic = None;
                        self.hovered_selection_anchor = false;
                        self.hover_position = None;
                        return EventResult::Consumed;
                    }
                    return EventResult::Ignored;
                }

                // If mouse rests inside the active hover card, keep tooltip visible and update link hover
                if let (Some(diag), Some(hover_pt)) = (&self.hovered_diagnostic, self.hover_position) {
                    let card_rect = Self::hover_card_bounds(diag, hover_pt, bounds, &font);
                    if card_rect.contains(mouse.position) {
                        return EventResult::Consumed;
                    }
                }
                if let Some(hover_pt) = self
                    .hover_position
                    .filter(|_| self.hovered_selection_anchor && self.selection_anchor_offset.is_some())
                {
                    let card_rect = Self::selection_anchor_hover_bounds(hover_pt, bounds, &font);
                    if card_rect.contains(mouse.position) {
                        return EventResult::Consumed;
                    }
                }
                if self.lsp_hover.is_some() {
                    let mut hs = self.hover_surface.lock();
                    if hs.last_bounds.is_some_and(|r| r.contains(mouse.position)) {
                        hs.hovered_point = Some(mouse.position);
                        return EventResult::Consumed;
                    }
                    hs.hovered_point = None;
                }

                let over_minimap = self
                    .minimap_rect_with_gutter(bounds, gutter_w)
                    .is_some_and(|r| r.contains(mouse.position));
                if over_minimap {
                    self.hover_request_position = None;
                    if self.hovered_diagnostic.is_some() || self.hovered_selection_anchor {
                        self.hovered_diagnostic = None;
                        self.hovered_selection_anchor = false;
                        self.hover_position = None;
                        return EventResult::Consumed;
                    }
                    return EventResult::Ignored;
                }

                if mouse.position.x >= bounds.min_x() + gutter_w {
                    let pos =
                        self.point_to_buffer_pos(mouse.position, bounds, gutter_w, &font, false);
                    self.hover_request_position = Some(pos);

                    if let Some(diag) = self.diagnostic_at_position(pos) {
                        let diag_cloned = diag.clone();
                        self.hovered_diagnostic = Some(diag_cloned);
                        self.hovered_selection_anchor = false;
                        self.hover_position = Some(mouse.position);
                        return EventResult::Consumed;
                    }
                    if let Some(anchor_rect) =
                        self.selection_anchor_screen_rect(bounds, gutter_w, &font)
                    {
                        let hit_rect = Rect::from_xywh(
                            anchor_rect.min_x() - 2.0,
                            anchor_rect.min_y(),
                            anchor_rect.width() + 4.0,
                            anchor_rect.height(),
                        );
                        if hit_rect.contains(mouse.position) {
                            self.hovered_diagnostic = None;
                            self.hovered_selection_anchor = true;
                            self.hover_position = Some(mouse.position);
                            return EventResult::Consumed;
                        }
                    }
                } else {
                    self.hover_request_position = None;
                }

                if self.hovered_diagnostic.is_some() || self.hovered_selection_anchor {
                    self.hovered_diagnostic = None;
                    self.hovered_selection_anchor = false;
                    self.hover_position = None;
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::MouseUp(mouse) => {
                let was_active = self.minimap_dragging
                    || self.scrollbar_dragging.is_some()
                    || self.is_selecting;
                let prev_drag_mode =
                    std::mem::replace(&mut self.drag_mode, DragSelectionMode::None);
                self.minimap_dragging = false;
                self.minimap_state.dragging = false;
                self.scrollbar_dragging = None;
                self.is_selecting = false;
                if let DragSelectionMode::DragText {
                    source,
                    drop_target,
                    moved,
                } = prev_drag_mode
                {
                    if moved && (drop_target < source.start() || drop_target > source.end()) {
                        self.drag_drop_selection(drop_target, mouse.modifiers.ctrl);
                    } else {
                        self.cursor_state.clear_secondary_cursors();
                        self.cursor_state.set_primary(drop_target);
                    }
                    return EventResult::Consumed;
                }
                if was_active {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImeEnabled => {
                self.ime_enabled = true;
                if self.is_focused {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImeDisabled => {
                self.ime_enabled = false;
                let had_preedit =
                    self.ime_composition.take().is_some() || self.find_replace.ime_composition.is_some();
                self.find_replace.clear_ime_preedit();
                if self.is_focused || had_preedit {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImePreedit { text, cursor } => {
                if !self.is_focused {
                    return EventResult::Ignored;
                }
                self.cursor_blink_visible = true;
                if self.find_replace.is_visible {
                    self.find_replace.set_ime_preedit(text.clone(), *cursor);
                } else if text.is_empty() {
                    self.ime_composition = None;
                } else {
                    self.ime_composition = Some(ImeComposition::new(text.clone(), *cursor));
                }
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) => {
                if !self.is_focused {
                    return EventResult::Ignored;
                }
                self.cursor_blink_visible = true;
                if self.find_replace.is_visible {
                    if self.find_replace.commit_ime(text) {
                        self.recompute_find_matches(true);
                    }
                    return EventResult::Consumed;
                }
                let was_composing = self.ime_composition.take().is_some();
                if !text.is_empty() {
                    self.insert_text(text);
                    EventResult::Consumed
                } else if was_composing {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

fn line_visual_indent_cols(line: &str, tab_size: usize) -> Option<usize> {
    let ts = tab_size.max(1);
    let mut cols = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => cols += 1,
            '\t' => cols += ts - (cols % ts),
            _ => return Some(cols),
        }
    }
    None
}

fn is_word_boundary_char(ch: char, separators: &str) -> bool {
    !ch.is_whitespace() && !separators.contains(ch)
}

fn control_char_display(ch: char) -> Option<String> {
    match ch {
        '\t' | '\n' | '\r' => None,
        '\x00'..='\x1f' => Some(format!("^{}", (ch as u8 + b'@') as char)),
        '\x7f' => Some("^?".to_string()),
        '\u{200B}'
        | '\u{200C}'
        | '\u{200D}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}'
        | '\u{FEFF}' => Some(format!("U+{:04X}", ch as u32)),
        _ => None,
    }
}

fn normalize_text_eol(text: &str, eol: &str) -> String {
    let want_crlf = eol == "\r\n";
    let mut out = String::with_capacity(text.len() + if want_crlf { 8 } else { 0 });
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push_str(if want_crlf { "\r\n" } else { "\n" });
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
        } else if bytes[i] == b'\n' {
            out.push_str(if want_crlf { "\r\n" } else { "\n" });
            i += 1;
        } else if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn reindent_pasted_multiline(text: &str, target_indent: &str, eol: &str) -> String {
    let lf = normalize_text_eol(text, "\n");
    let lines: Vec<&str> = lf.split('\n').collect();
    if lines.len() <= 1 {
        return normalize_text_eol(text, eol);
    }
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            l.bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count()
        })
        .min()
        .unwrap_or(0);

    let mut out = String::with_capacity(lf.len() + lines.len() * (target_indent.len() + 2));
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push_str(eol);
        }
        let leading = line
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let strip = min_indent.min(leading);
        let stripped = &line[strip..];
        if idx == 0 {
            // Cursor is already positioned after `target_indent` on line 0.
            out.push_str(stripped);
        } else if line.trim().is_empty() {
            // Do not inject trailing spaces onto blank intermediate/final lines.
        } else {
            out.push_str(target_indent);
            out.push_str(stripped);
        }
    }
    out
}

fn adapt_enter_action_eol(raw_ins: &str, raw_back: usize, eol: &str) -> (String, usize) {
    if eol != "\r\n" {
        return (raw_ins.to_string(), raw_back);
    }
    let mut split = raw_ins.len().saturating_sub(raw_back);
    while split > 0 && !raw_ins.is_char_boundary(split) {
        split -= 1;
    }
    let head = normalize_text_eol(&raw_ins[..split], eol);
    let tail = normalize_text_eol(&raw_ins[split..], eol);
    let back = tail.len();
    (format!("{head}{tail}"), back)
}

fn clamp_utf16_col(s: &str, desired_col: usize) -> usize {
    // Byte-level helpers with an ASCII shortcut: this runs on every cursor move, also in
    // megabyte-long lines (hand-test note C3).
    let byte = crate::model::piece_table::utf16_col_to_byte_offset(s, desired_col);
    crate::model::piece_table::byte_offset_to_utf16_col(s, byte)
}

fn clamp_position_to_buffer(buf: &PieceTable, pos: Position) -> Position {
    let line_count = buf.line_count().max(1);
    let line = pos.line.min(line_count - 1);
    let content = buf.get_line_content(line).unwrap_or_default();
    let col = clamp_utf16_col(&content, pos.column);
    Position::new(line, col)
}

fn clamp_selection_to_buffer(buf: &PieceTable, sel: &Selection) -> Selection {
    Selection::new(
        clamp_position_to_buffer(buf, sel.anchor),
        clamp_position_to_buffer(buf, sel.active),
    )
}


/// Zero-shaping visual-width candidate estimator returning `(visual_cols, proportional_weighted_units)`.
fn estimate_line_width_candidates(line: &str, tab_size: usize) -> (usize, usize) {
    let tab = tab_size.max(1);
    if line.is_ascii() {
        let bytes = line.as_bytes();
        let mut cols = 0usize;
        let mut weighted = 0usize;
        for &b in bytes {
            if b == b'\t' {
                let step = tab - (cols % tab);
                cols += step;
                weighted += step * 10;
            } else {
                cols += 1;
                weighted += match b {
                    b'W' | b'M' | b'@' | b'%' | b'm' | b'w' => 15,
                    b'i' | b'l' | b'I' | b'1' | b'.' | b',' | b':' | b';' | b'|' | b'!' | b'\''
                    | b' ' => 6,
                    _ => 10,
                };
            }
        }
        return (cols, weighted);
    }
    let mut cols = 0usize;
    let mut weighted = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let step = tab - (cols % tab);
            cols += step;
            weighted += step * 10;
        } else {
            let w = unicode_width::UnicodeWidthChar::width(ch)
                .unwrap_or(1)
                .max(1);
            cols += w;
            weighted += if w >= 2 { 22 } else { 10 };
        }
    }
    (cols, weighted)
}

#[allow(clippy::too_many_arguments)]
fn push_clipped_code_glyph_run(
    scene: &mut Scene,
    text: &str,
    x: f32,
    y: f32,
    color: Rgba,
    font: &FontMetrics,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    clip_rect: Rect,
    tab_size: usize,
) {
    push_clipped_code_glyph_run_with_width(
        scene,
        text,
        x,
        y,
        color,
        font,
        bold,
        italic,
        underline,
        strikethrough,
        clip_rect,
        tab_size,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn push_clipped_code_glyph_run_with_width(
    scene: &mut Scene,
    text: &str,
    x: f32,
    y: f32,
    color: Rgba,
    font: &FontMetrics,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    clip_rect: Rect,
    tab_size: usize,
    known_width: Option<f32>,
) {
    if text.is_empty()
        || !x.is_finite()
        || !y.is_finite()
        || !clip_rect.is_finite_positive()
        || !font.line_height.is_finite()
        || font.line_height <= 0.0
        || !font.font_size.is_finite()
        || x >= clip_rect.max_x()
    {
        return;
    }

    let (byte_start, clipped_x) = if x < clip_rect.min_x() {
        let start_utf16 =
            font.hit_test_line_utf16(text, (clip_rect.min_x() - x).max(0.0), tab_size, false);
        let b_start = utf16_col_to_byte_offset(text, start_utf16);
        if b_start >= text.len() {
            return;
        }
        let cx = x + font.line_prefix_width(text, b_start, tab_size);
        (b_start, cx)
    } else {
        (0, x)
    };

    if !clipped_x.is_finite()
        || !clip_rect.max_x().is_finite()
        || clipped_x >= clip_rect.max_x()
    {
        return;
    }
    let avail_w = (clip_rect.max_x() - clipped_x).max(0.0);
    if !avail_w.is_finite() || avail_w <= 0.0 {
        return;
    }

    let rest = &text[byte_start..];
    let rest_w = if byte_start == 0 {
        known_width.unwrap_or_else(|| font.line_full_width(rest, tab_size))
    } else {
        font.line_full_width(rest, tab_size)
    };
    let (end_byte, measured_w) = if rest_w.is_finite() && rest_w <= avail_w {
        (rest.len(), rest_w)
    } else {
        let hit_utf16 = font.hit_test_line_utf16(rest, avail_w, tab_size, false);
        let mut eb = utf16_col_to_byte_offset(rest, hit_utf16.saturating_add(1));
        if eb == 0 {
            eb = rest.chars().next().map_or(0, char::len_utf8);
        }
        eb = eb.min(rest.len());
        (eb, font.line_prefix_width(rest, eb, tab_size))
    };
    let clipped_text = rest[..end_byte].to_string();
    if clipped_text.is_empty() {
        return;
    }
    let mut clipped_w = if measured_w.is_finite() {
        measured_w.min(avail_w)
    } else {
        avail_w
    };
    while clipped_x + clipped_w > clip_rect.max_x() && clipped_w > 0.0 {
        clipped_w = f32::from_bits(clipped_w.to_bits() - 1);
    }
    let bounds = Rect::from_xywh(clipped_x, y, clipped_w, font.line_height);
    if !bounds.is_finite() {
        return;
    }
    let mut run = GlyphRun::new(
        clipped_text,
        Point::new(clipped_x, y),
        bounds,
        color,
        font.font_size,
    )
    .with_font_metrics(font);
    if bold || italic || underline {
        run = run.with_style(bold, italic, underline);
    }
    if strikethrough {
        run = run.with_strikethrough(true);
    }
    scene.push_text(run);
}

#[derive(Debug, Clone, Copy, Default)]
struct BracketScanState {
    block_comment_depth: usize,
    in_html_comment: bool,
    rust_raw_hashes: Option<usize>,
}

impl BracketScanState {
    fn reset_on_long_line(&mut self) {
        self.block_comment_depth = 0;
        self.in_html_comment = false;
        self.rust_raw_hashes = None;
    }
}

/// Scan a single line for code-only bracket positions `(byte_offset_in_line, byte)` while
/// updating cross-line comment/raw-string state. Never allocates a full-buffer string or mask.
fn scan_line_code_brackets(
    line: &str,
    lang: &str,
    state: &mut BracketScanState,
    mut out: Option<&mut Vec<(usize, u8)>>,
) {
    let bytes = line.as_bytes();
    let hash_comments = matches!(
        lang,
        "python"
            | "yaml"
            | "toml"
            | "shellscript"
            | "shell"
            | "sh"
            | "bash"
            | "zsh"
            | "ruby"
            | "perl"
            | "dockerfile"
            | "makefile"
    );
    let html_comments = matches!(lang, "html" | "xml");
    let rust_like = lang == "rust";

    let mut i = 0usize;
    while i < bytes.len() {
        if state.in_html_comment {
            if let Some(pos) = bytes[i..].windows(3).position(|w| w == b"-->") {
                i += pos + 3;
                state.in_html_comment = false;
                continue;
            } else {
                return;
            }
        }
        if state.block_comment_depth > 0 {
            if rust_like && bytes[i..].starts_with(b"/*") {
                state.block_comment_depth += 1;
                i += 2;
                continue;
            }
            if bytes[i..].starts_with(b"*/") {
                state.block_comment_depth -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(hashes) = state.rust_raw_hashes {
            if bytes[i] == b'"' {
                let end = i + 1 + hashes;
                if end <= bytes.len() && bytes[i + 1..end].iter().all(|&b| b == b'#') {
                    state.rust_raw_hashes = None;
                    i = end;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        if hash_comments && bytes[i] == b'#' {
            return;
        }
        if html_comments && bytes[i..].starts_with(b"<!--") {
            state.in_html_comment = true;
            i += 4;
            continue;
        }
        if !hash_comments && !html_comments && bytes[i..].starts_with(b"//") {
            return;
        }
        if !hash_comments && !html_comments && bytes[i..].starts_with(b"/*") {
            state.block_comment_depth = 1;
            i += 2;
            continue;
        }

        // Rust raw strings: `r"..."`, `r#"..."#`, `br#"..."#`
        if rust_like
            && bytes[i] == b'r'
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')
                || (bytes[i - 1] == b'b'
                    && (i == 1
                        || !(bytes[i - 2].is_ascii_alphanumeric() || bytes[i - 2] == b'_'))))
        {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] == b'#' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                state.rust_raw_hashes = Some(j - (i + 1));
                i = j + 1;
                continue;
            }
        }

        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
                if b == b'"' {
                    break;
                }
            }
            continue;
        }
        if bytes[i] == b'\'' {
            if rust_like {
                let rest = &line[i + 1..];
                let mut chars = rest.char_indices();
                let mut char_lit_end = None;
                if let Some((_, c1)) = chars.next() {
                    if c1 == '\\' {
                        for (idxk, ck) in chars.by_ref().take(12) {
                            if ck == '\'' {
                                char_lit_end = Some(i + 1 + idxk + 1);
                                break;
                            }
                        }
                    } else if let Some((idx2, '\'')) = chars.next() {
                        char_lit_end = Some(i + 1 + idx2 + 1);
                    }
                }
                if let Some(end) = char_lit_end {
                    i = end;
                    continue;
                }
                // Otherwise Rust lifetime token `'a`
                i += 1;
                continue;
            } else {
                i += 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if b == b'\'' {
                        break;
                    }
                }
                continue;
            }
        }

        if matches!(bytes[i], b'(' | b')' | b'[' | b']' | b'{' | b'}') {
            if let Some(vec) = out.as_deref_mut() {
                vec.push((i, bytes[i]));
            }
        }
        i += 1;
    }
}

fn render_squiggly_wave(scene: &mut Scene, start_x: f32, end_x: f32, y: f32, color: Rgba) {
    if !start_x.is_finite()
        || !end_x.is_finite()
        || !y.is_finite()
        || end_x <= start_x
        || !(y - 1.5).is_finite()
        || !(y + 2.0).is_finite()
    {
        return;
    }
    let width = end_x - start_x;
    if !width.is_finite() || width <= 0.0 || start_x.abs() > 1e7 || end_x.abs() > 1e7 {
        return;
    }
    scene.push_finite_path(VectorPath::wavy_underline(
        Point::new(start_x, y),
        width,
        color,
        1.25,
        1.2,
        5.0,
    ));
}

pub fn get_builtin_completions(
    lang: &str,
    trigger_char: Option<char>,
    text: &str,
    current_prefix: Option<&str>,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();

    if trigger_char == Some('.') {
        match lang {
            "rust" => {
                items.push(
                    CompletionItem::new("clone")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&self) -> Self")
                        .with_doc("Returns a copy of the value.")
                        .with_insert_text("clone()"),
                );
                items.push(
                    CompletionItem::new("to_string")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&self) -> String")
                        .with_doc("Converts the given value to a String.")
                        .with_insert_text("to_string()"),
                );
                items.push(
                    CompletionItem::new("len")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&self) -> usize")
                        .with_doc("Returns the number of elements in the container.")
                        .with_insert_text("len()"),
                );
                items.push(
                    CompletionItem::new("is_empty")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&self) -> bool")
                        .with_doc("Returns true if the container has a length of 0.")
                        .with_insert_text("is_empty()"),
                );
                items.push(
                    CompletionItem::new("iter")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&self) -> Iter<'_, T>")
                        .with_doc("Returns an iterator over the slice.")
                        .with_insert_text("iter()"),
                );
                items.push(
                    CompletionItem::new("map")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn<B, F>(self, f: F) -> Map<Self, F>")
                        .with_doc("Takes a closure and creates an iterator which calls that closure on each element.")
                        .with_insert_text("map(|$1| $0)"),
                );
                items.push(
                    CompletionItem::new("unwrap")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(self) -> T")
                        .with_doc("Returns the contained Some or Ok value, or panics.")
                        .with_insert_text("unwrap()"),
                );
                items.push(
                    CompletionItem::new("push")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&mut self, value: T)")
                        .with_doc("Appends an element to the back of a collection.")
                        .with_insert_text("push($0)"),
                );
                items.push(
                    CompletionItem::new("contains")
                        .with_kind(CompletionItemKind::Method)
                        .with_detail("fn(&self, x: &T) -> bool")
                        .with_insert_text("contains(&$0)"),
                );
            }
            // JS/TS members come from the language service, which knows the receiver's type
            // (an object literal's keys, array or string methods); a fixed list here mixed
            // array methods into every `obj.` (hand-test note N3).
            "python" => {
                for (name, detail, doc) in [
                    (
                        "append",
                        "def append(self, object: _T) -> None",
                        "Append object to the end of the list.",
                    ),
                    (
                        "extend",
                        "def extend(self, iterable: Iterable[_T]) -> None",
                        "Extend list by appending elements from the iterable.",
                    ),
                    (
                        "get",
                        "def get(self, key: _KT, default: _VT = ...) -> _VT",
                        "Return the value for key if key is in the dictionary.",
                    ),
                    (
                        "keys",
                        "def keys(self) -> dict_keys",
                        "Return a new view of the dictionary's keys.",
                    ),
                    (
                        "values",
                        "def values(self) -> dict_values",
                        "Return a new view of the dictionary's values.",
                    ),
                    (
                        "items",
                        "def items(self) -> dict_items",
                        "Return a new view of the dictionary's items.",
                    ),
                    (
                        "split",
                        "def split(self, sep: str | None = None) -> list[str]",
                        "Return a list of the words in the string.",
                    ),
                    (
                        "strip",
                        "def strip(self, chars: str | None = None) -> str",
                        "Return a copy of the string with whitespace removed.",
                    ),
                ] {
                    items.push(
                        CompletionItem::new(name)
                            .with_kind(CompletionItemKind::Method)
                            .with_detail(detail)
                            .with_doc(doc)
                            .with_insert_text(format!("{}()", name)),
                    );
                }
            }
            _ => {}
        }
    } else if trigger_char == Some(':') {
        if lang == "rust" {
            items.push(
                CompletionItem::new("new")
                    .with_kind(CompletionItemKind::Function)
                    .with_detail("fn() -> Self")
                    .with_doc("Constructs a new instance.")
                    .with_insert_text("new()"),
            );
            items.push(
                CompletionItem::new("default")
                    .with_kind(CompletionItemKind::Function)
                    .with_detail("fn() -> Self")
                    .with_doc("Returns the default value for the type.")
                    .with_insert_text("default()"),
            );
            items.push(
                CompletionItem::new("from")
                    .with_kind(CompletionItemKind::Function)
                    .with_detail("fn(t: T) -> Self")
                    .with_doc("Converts to this type from the input type.")
                    .with_insert_text("from($0)"),
            );
        }
    } else {
        match lang {
            "rust" => {
                let keywords = [
                    "fn", "let", "mut", "pub", "struct", "enum", "impl", "trait", "match", "if",
                    "else", "return", "use", "mod", "crate", "self", "Self", "true", "false",
                    "async", "await", "where", "for", "while", "loop", "break", "continue", "type",
                ];
                for kw in keywords {
                    items.push(CompletionItem::new(kw).with_kind(CompletionItemKind::Keyword));
                }

                let types = [
                    "String", "Vec", "Option", "Result", "Some", "None", "Ok", "Err", "HashMap",
                    "Arc", "Mutex", "RwLock", "Box", "u8", "u32", "u64", "i32", "i64", "f32",
                    "f64", "bool", "usize",
                ];
                for t in types {
                    items.push(CompletionItem::new(t).with_kind(CompletionItemKind::Struct));
                }

                items.push(
                    CompletionItem::new("println!")
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail("macro")
                        .with_doc("Prints to the standard output, with a newline.")
                        .with_insert_text("println!(\"{}\", $0);"),
                );
                items.push(
                    CompletionItem::new("eprintln!")
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail("macro")
                        .with_doc("Prints to the standard error, with a newline.")
                        .with_insert_text("eprintln!(\"{}\", $0);"),
                );
                items.push(
                    CompletionItem::new("fn")
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail("Function template")
                        .with_doc("Define a new function.")
                        .with_insert_text("fn ${1:name}() {\n    $0\n}"),
                );
                items.push(
                    CompletionItem::new("struct")
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail("Struct template")
                        .with_doc("Define a new struct.")
                        .with_insert_text("struct ${1:Name} {\n    $0\n}"),
                );
            }
            "javascript" | "typescript" => {
                let keywords = [
                    "function", "const", "let", "var", "if", "else", "return", "import", "export",
                    "from", "class", "async", "await", "try", "catch", "throw", "new", "this",
                    "typeof", "instanceof", "null", "undefined", "true", "false",
                ];
                for kw in keywords {
                    items.push(CompletionItem::new(kw).with_kind(CompletionItemKind::Keyword));
                }
                items.push(
                    CompletionItem::new("console.log")
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail("console.log(data)")
                        .with_doc("Prints output to the console.")
                        .with_insert_text("console.log($0);"),
                );
            }
            "python" => {
                let keywords = [
                    "def", "class", "import", "from", "as", "if", "elif", "else", "for", "while",
                    "return", "yield", "try", "except", "finally", "with", "raise", "pass", "True",
                    "False", "None", "lambda", "async", "await",
                ];
                for kw in keywords {
                    items.push(CompletionItem::new(kw).with_kind(CompletionItemKind::Keyword));
                }
                items.push(
                    CompletionItem::new("print")
                        .with_kind(CompletionItemKind::Snippet)
                        .with_detail("print(*values)")
                        .with_doc("Prints values to a stream, or to sys.stdout by default.")
                        .with_insert_text("print($0)"),
                );
            }
            _ => {}
        }

        // Scan identifiers from document text
        let mut seen = std::collections::HashSet::new();
        for word in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if word.len() >= 3
                && !word.chars().next().unwrap().is_ascii_digit()
                && Some(word) != current_prefix
                && seen.insert(word)
                && !items.iter().any(|i| i.label == word)
            {
                items.push(CompletionItem::new(word).with_kind(CompletionItemKind::Variable));
            }
        }
    }

    items
}

fn conflict_tint_for_line(
    conflicts: &[ConflictRegion],
    line_idx: usize,
    theme: &WorkbenchThemeStyles,
) -> Option<Rgba> {
    for c in conflicts {
        if line_idx == c.header_line {
            return Some(theme.diff.merge_current_header_bg);
        }
        if c.current_range.contains_line(line_idx) {
            return Some(theme.diff.merge_current_content_bg);
        }
        if c.base_marker_line == Some(line_idx) {
            return Some(theme.diff.merge_common_header_bg);
        }
        if c.base_range.is_some_and(|r| r.contains_line(line_idx)) {
            return Some(theme.diff.merge_common_content_bg);
        }
        if line_idx == c.separator_line {
            return Some(theme.diff.merge_common_header_bg);
        }
        if c.incoming_range.contains_line(line_idx) {
            return Some(theme.diff.merge_incoming_content_bg);
        }
        if line_idx == c.end_marker_line {
            return Some(theme.diff.merge_incoming_header_bg);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::Range;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::MouseEvent;

    /// Hand-test note E3: a two-space CSS file is detected as `Spaces: 2`.
    #[test]
    fn test_guess_indentation() {
        let css = "a {\n  color: red;\n  b {\n    x: 1;\n  }\n}\n";
        let pt = |t: &str| crate::model::PieceTable::from_str(t);
        assert_eq!(guess_indentation(&pt(css)), Some((true, 2)));
        let four = "fn a() {\n    let x = 1;\n    if x {\n        y();\n    }\n}\n";
        assert_eq!(guess_indentation(&pt(four)), Some((true, 4)));
        assert_eq!(guess_indentation(&pt("a\n\tb\n\tc\n")), Some((false, 0)));
        assert_eq!(guess_indentation(&pt("one\ntwo\n")), None);
    }

    #[test]
    fn detected_indentation_wins_over_settings_and_hand_picks_win_over_both() {
        let mut view = EditorView::from_str("a {\n  color: red;\n}\n");
        view.apply_indentation_settings(4, true, true);
        assert_eq!((view.insert_spaces, view.tab_size), (true, 2));
        assert_eq!(view.indent_unit(), "  ");
        view.apply_indentation_settings(4, true, false);
        assert_eq!((view.insert_spaces, view.tab_size), (true, 4));
        let mut plain = EditorView::from_str("one\ntwo\n");
        plain.apply_indentation_settings(3, false, true);
        assert_eq!((plain.insert_spaces, plain.tab_size), (false, 3));
        view.set_indentation_by_hand(Some(false), Some(8));
        view.apply_indentation_settings(4, true, true);
        assert_eq!((view.insert_spaces, view.tab_size), (false, 8));
    }

    /// Hand-test notes E6 / L1: typing `<p>` in HTML adds `</p>` after the cursor.
    #[test]
    fn test_html_auto_closing_tags() {
        assert_eq!(html_tag_to_auto_close("<p>").as_deref(), Some("p"));
        assert_eq!(
            html_tag_to_auto_close("  <div class=\"a > b\">").as_deref(),
            None,
            "a quote still open means the > is inside an attribute"
        );
        assert_eq!(
            html_tag_to_auto_close("<my-el data-x='1'>").as_deref(),
            Some("my-el")
        );
        for no in ["<br>", "<img src=\"a.png\">", "</p>", "<!DOCTYPE html>", "<a/>", "a > b"] {
            assert_eq!(html_tag_to_auto_close(no), None, "{no}");
        }

        let mut view = EditorView::from_str("");
        view.language_id = Some("html".to_string());
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        for ch in "<p>".chars() {
            view.handle_event(
                &InputEvent::KeyDown(
                    rustcode_platform::render::KeyEvent::new(KeyCode::Char(ch), Modifiers::none())
                        .with_text(ch.to_string()),
                ),
                bounds,
            );
        }
        assert_eq!(view.text(), "<p></p>");
        assert_eq!(view.primary_position(), Position::new(0, 3));
    }

    /// Hand-test note P3: scrollbar sliders show only when the content overflows, while the
    /// pointer is over the editor, and fade out after it leaves.
    #[test]
    fn scrollbar_slider_shows_on_hover_only_when_content_overflows() {
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let slider_count = |view: &EditorView| {
            let track = view
                .vertical_scrollbar_rect(bounds, view.gutter_width(&font))
                .expect("vertical track");
            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);
            scene
                .quads()
                .iter()
                .filter(|q| {
                    q.bounds.min_x() >= track.min_x()
                        && q.bounds.max_x() <= track.max_x()
                        && (q.bounds.width() - (track.width() - 4.0)).abs() < 0.01
                        && q.bounds.height() >= 20.0
                })
                .count()
        };

        let long: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let mut view = EditorView::from_str(&long);
        assert_eq!(slider_count(&view), 0, "hidden until the pointer enters");
        assert!(view.set_pointer_inside(true));
        assert_eq!(view.scrollbar_slider_opacity(Instant::now()), 1.0);
        assert_eq!(slider_count(&view), 1);
        assert!(view.set_pointer_inside(false));
        assert!(view.is_scrollbar_fading(Instant::now()));
        let later = Instant::now() + SCROLLBAR_FADE;
        assert_eq!(view.scrollbar_slider_opacity(later), 0.0);
        assert!(!view.is_scrollbar_fading(later));

        // Scrolling without the pointer (keyboard, Page Down) shows the slider for a moment too.
        view.scroll_top = 300.0;
        assert_eq!(slider_count(&view), 1);
        let soon = Instant::now() + rustcode_platform::render::SCROLLBAR_HIDE_DELAY / 2;
        assert_eq!(view.scrollbar_slider_opacity(soon), 1.0);
        assert!(view.is_scrollbar_fading(soon));

        let mut short = EditorView::from_str("a\nb\nc\nd\n");
        short.set_pointer_inside(true);
        assert_eq!(slider_count(&short), 0, "a 4-line file does not overflow");
    }

    #[test]
    fn test_editor_view_render_and_input() {
        let content = "fn main() {\n    println!(\"RustCode\");\n}\n";
        let mut view = EditorView::from_str(content);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Verify scene contains quads (background, gutter, highlight, cursor) and text runs
        assert!(!scene.quads().is_empty());
        assert!(!scene.glyph_runs().is_empty());
        assert!(scene.contains_text("println!(\"RustCode\");"));

        // Type a character
        let key_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('x'),
            Modifiers::none(),
        ));
        view.handle_event(&key_ev, bounds);
        assert_eq!(view.primary_position(), Position::new(0, 1));
        assert!(view.text().starts_with("xfn main()"));

        // Backspace
        let bs_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Backspace,
            Modifiers::none(),
        ));
        view.handle_event(&bs_ev, bounds);
        assert_eq!(view.primary_position(), Position::new(0, 0));
        assert!(view.text().starts_with("fn main()"));

        // Mouse click on line 1
        let click_ev = InputEvent::MouseDown(
            MouseEvent::new(
                Point::new(bounds.min_x() + view.gutter_width(&font) + 20.0, bounds.min_y() + font.line_height + 5.0),
                rustcode_platform::render::MouseButton::Left,
            ),
        );
        view.handle_event(&click_ev, bounds);
        assert_eq!(view.primary_position().line, 1);
    }

    #[test]
    fn test_editor_view_multibyte_utf8_editing_and_undo() {
        let content = "🦀hello";
        let mut view = EditorView::from_str(content);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Move cursor right past '🦀' (2 UTF-16 code units, 4 UTF-8 bytes)
        view.move_cursor_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 2));

        // Backspace deletes '🦀' cleanly
        let bs_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Backspace,
            Modifiers::none(),
        ));
        view.handle_event(&bs_ev, bounds);
        assert_eq!(view.text(), "hello");
        assert_eq!(view.primary_position(), Position::new(0, 0));

        // Undo restores '🦀hello' with cursor at (0, 2)
        assert!(view.undo());
        assert_eq!(view.text(), "🦀hello");
        assert_eq!(view.primary_position(), Position::new(0, 2));

        // Move to start, then delete forwards
        view.move_cursor_home(false);
        assert_eq!(view.primary_position(), Position::new(0, 0));
        let del_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Delete,
            Modifiers::none(),
        ));
        view.handle_event(&del_ev, bounds);
        assert_eq!(view.text(), "hello");

        // Undo delete forwards restores '🦀hello'
        assert!(view.undo());
        assert_eq!(view.text(), "🦀hello");
    }

    #[test]
    fn test_editor_view_selection_replacement_and_shift_navigation() {
        let content = "hello world";
        let mut view = EditorView::from_str(content);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Shift+Right 5 times to select "hello"
        for _ in 0..5 {
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::ArrowRight,
                    Modifiers { ctrl: false, shift: true, alt: false, meta: false },
                )),
                bounds,
            );
        }

        assert_eq!(view.cursor_state.primary().anchor, Position::new(0, 0));
        assert_eq!(view.cursor_state.primary().active, Position::new(0, 5));
        assert!(!view.cursor_state.primary().is_empty());

        // Type 'H' replaces "hello" with "H"
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('h'),
                Modifiers { ctrl: false, shift: true, alt: false, meta: false },
            )),
            bounds,
        );
        assert_eq!(view.text(), "H world");
        assert_eq!(view.primary_position(), Position::new(0, 1));

        // Ctrl+A selects all
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('a'),
                Modifiers { ctrl: true, shift: false, alt: false, meta: false },
            )),
            bounds,
        );
        assert_eq!(view.cursor_state.primary().anchor, Position::new(0, 0));
        assert_eq!(view.cursor_state.primary().active, Position::new(0, 7));

        // Backspace deletes entire selection
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Backspace,
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(view.text(), "");
        assert_eq!(view.primary_position(), Position::new(0, 0));

        // Undo restores text
        assert!(view.undo());
        assert_eq!(view.text(), "H world");
    }

    #[test]
    fn test_editor_view_gutter_click_line_selection() {
        let content = "first line\nsecond line\nthird line\n";
        let mut view = EditorView::from_str(content);
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Click in gutter at line 1 (second line)
        let click_y = bounds.min_y() + font.line_height + 5.0;
        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(bounds.min_x() + 10.0, click_y),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);

        // Entire line 1 selected
        assert_eq!(view.cursor_state.primary().anchor, Position::new(1, 0));
        assert_eq!(view.cursor_state.primary().active, Position::new(1, 11)); // "second line".len() == 11
    }

    #[test]
    fn test_editor_view_syntax_highlighted_rendering() {
        use rustcode_platform::render::Rgba;
        use rustcode_platform::theme::ThemeService;

        let content = "pub fn main() {\n    let msg = \"RustCode\";\n}\n";
        let mut view = EditorView::from_str(content);
        let registry = GrammarRegistry::new();
        let theme = ThemeService::default_dark_theme();

        view.set_language("rust", theme.clone(), &registry);

        let font = FontMetrics::default_monospace();
        let theme_styles = WorkbenchThemeStyles::from_theme(&theme);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme_styles, &font, &mut scene);

        // Verify keyword color (#C586C0) and string color (#CE9178) exist in the scene glyph runs
        let keyword_color = Rgba::from_hex("#C586C0").unwrap();
        let string_color = Rgba::from_hex("#CE9178").unwrap();

        let has_keyword = scene.glyph_runs().iter().any(|r| r.color == keyword_color);
        let has_string = scene.glyph_runs().iter().any(|r| r.color == string_color);

        assert!(has_keyword, "Scene should contain keyword color #C586C0");
        assert!(has_string, "Scene should contain string color #CE9178");
    }

    #[test]
    fn test_editor_view_document_dirty_and_save() {
        let tmp_dir = std::env::temp_dir().join(format!("rustcode_view_doc_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let file_path = tmp_dir.join("main.rs");

        let fs = FileSystemService::new();
        let doc = Arc::new(RwLock::new(TextDocument::new(
            "fn hello() {}",
            Some(file_path.clone()),
            Some("rust"),
        )));

        let mut view = EditorView::new(doc.read().buffer.clone()).with_document(doc.clone());
        assert!(!view.is_dirty());

        // Type text
        view.insert_text(" ");
        assert!(view.is_dirty());

        // Save
        let meta = view.save_sync(&fs).unwrap();
        assert!(!view.is_dirty());
        assert_eq!(meta.path, file_path);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_editor_view_unicode_rendering_and_scrolled_multiline_comment() {
        use rustcode_platform::render::Rgba;
        use rustcode_platform::theme::ThemeService;

        let content = "/* start block\nmiddle line without end\nend block */\nlet café_π = \"☕\";\n";
        let mut view = EditorView::from_str(content);
        let registry = GrammarRegistry::new();
        let theme = ThemeService::default_dark_theme();
        view.set_language("rust", theme.clone(), &registry);

        let font = FontMetrics::default_monospace();
        let theme_styles = WorkbenchThemeStyles::from_theme(&theme);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Test normal rendering
        let mut scene = Scene::new();
        view.render(bounds, &theme_styles, &font, &mut scene);

        let comment_color = Rgba::from_hex("#6A9955").unwrap();
        let keyword_color = Rgba::from_hex("#C586C0").unwrap();

        assert!(scene.glyph_runs().iter().any(|r| r.color == comment_color));
        assert!(scene.glyph_runs().iter().any(|r| r.color == keyword_color));

        // Test scrolling down: starting from line 1 (middle line of comment)
        view.scroll_top = 1.0;
        let mut scene2 = Scene::new();
        view.render(bounds, &theme_styles, &font, &mut scene2);
        assert!(scene2.glyph_runs().iter().any(|r| r.color == comment_color));
    }

    #[test]
    fn test_editor_view_autocomplete_trigger_characters_and_commit() {
        let content = "let x = foo;";
        let mut view = EditorView::from_str(content);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Move cursor right after "foo" (column 11)
        view.set_primary_position(Position::new(0, 11));

        // Type trigger character '.'
        let dot_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('.'),
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        let res = view.handle_event(&dot_key, bounds);
        assert_eq!(res, EventResult::Consumed);

        // Autocomplete popover should now be visible with method suggestions
        assert!(view.autocomplete.is_visible);
        assert!(view.autocomplete.filtered_items.iter().any(|(i, _)| i.label == "clone"));

        // Render scene with autocomplete popup active
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("clone"));
        assert!(scene.contains_text("fn(&self) -> Self"));

        // Type 'c' to filter candidates
        let c_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('c'),
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        view.handle_event(&c_key, bounds);
        assert_eq!(view.autocomplete.selected_item().unwrap().label, "clone");

        // Commit with Tab
        let tab_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Tab,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        let res = view.handle_event(&tab_key, bounds);
        assert_eq!(res, EventResult::Consumed);

        // Popover should be dismissed and buffer text updated
        assert!(!view.autocomplete.is_visible);
        assert_eq!(view.text(), "let x = foo.clone();");
        assert_eq!(view.primary_position(), Position::new(0, 19));
    }

    #[test]
    fn test_editor_view_autocomplete_ctrl_space_and_snippet() {
        let mut view = EditorView::from_str("");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Press Ctrl+Space to trigger suggest
        let ctrl_space = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Space,
            rustcode_platform::keybindings::Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let res = view.handle_event(&ctrl_space, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(view.autocomplete.is_visible);

        // Arrow navigation
        let arrow_down = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowDown,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        view.handle_event(&arrow_down, bounds);

        let arrow_up = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowUp,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        view.handle_event(&arrow_up, bounds);

        // Type "pri" to filter to println! snippet
        for ch in "pri".chars() {
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Char(ch),
                    rustcode_platform::keybindings::Modifiers::none(),
                )),
                bounds,
            );
        }

        assert_eq!(view.autocomplete.selected_item().unwrap().label, "println!");

        // Commit with Enter
        let enter_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Enter,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        view.handle_event(&enter_key, bounds);

        assert!(!view.autocomplete.is_visible);
        assert_eq!(view.text(), "println!(\"{}\", );");
        // Cursor placed at tabstop $0 inside quotes
        assert_eq!(view.primary_position(), Position::new(0, 15));
    }

    #[test]
    fn test_editor_view_autocomplete_custom_provider_and_dismiss() {
        let mut view = EditorView::from_str("");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Attach custom completion provider
        view = view.with_completion_provider(Arc::new(|_lang, _pos, _trigger| {
            vec![
                CompletionItem::new("custom_feature")
                    .with_kind(CompletionItemKind::Function)
                    .with_detail("fn custom_feature() -> bool")
                    .with_doc("A custom extension-provided item.")
                    .with_insert_text("custom_feature()"),
            ]
        }));

        // Trigger with Ctrl+Space
        view.trigger_suggest(None);
        assert!(view.autocomplete.is_visible);
        assert!(view
            .autocomplete
            .filtered_items
            .iter()
            .any(|(i, _)| i.label == "custom_feature"));

        // Type "custom" to filter
        for ch in "custom".chars() {
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Char(ch),
                    rustcode_platform::keybindings::Modifiers::none(),
                )),
                bounds,
            );
        }
        assert_eq!(view.autocomplete.selected_item().unwrap().label, "custom_feature");

        // Escape dismisses
        let esc_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Escape,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        let res = view.handle_event(&esc_key, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(!view.autocomplete.is_visible);
        assert_eq!(view.text(), "custom");
    }

    #[test]
    fn test_editor_view_autocomplete_ctrl_space_with_existing_prefix_no_duplication() {
        let mut view = EditorView::from_str("let x = pri");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Move cursor to end of "pri" (column 11)
        view.set_primary_position(Position::new(0, 11));

        // Press Ctrl+Space
        let ctrl_space = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Space,
            rustcode_platform::keybindings::Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let res = view.handle_event(&ctrl_space, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(view.autocomplete.is_visible);

        // Verify println! is the top match
        assert_eq!(view.autocomplete.selected_item().unwrap().label, "println!");

        // Press Tab to commit
        let tab_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Tab,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        let res = view.handle_event(&tab_key, bounds);
        assert_eq!(res, EventResult::Consumed);

        assert!(!view.autocomplete.is_visible);
        // Prefix "pri" must have been replaced, NOT duplicated as "priprintln!"
        assert_eq!(view.text(), "let x = println!(\"{}\", );");
        assert_eq!(view.primary_position(), Position::new(0, 23));
    }

    #[test]
    fn test_editor_view_autocomplete_no_match_dismisses_and_restores_navigation() {
        let mut view = EditorView::from_str("line 1\nline 2\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        view.set_primary_position(Position::new(0, 0));

        // Trigger autocomplete
        view.trigger_suggest(None);
        assert!(view.autocomplete.is_visible);

        // Type characters that match nothing
        for ch in "xyz123".chars() {
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Char(ch),
                    rustcode_platform::keybindings::Modifiers::none(),
                )),
                bounds,
            );
        }

        // Popup should now be dismissed
        assert!(!view.autocomplete.is_visible);

        // Arrow Down should now move cursor normally instead of being swallowed
        let arrow_down = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowDown,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        view.handle_event(&arrow_down, bounds);
        assert_eq!(view.primary_position().line, 1);
    }

    #[test]
    fn test_editor_view_diagnostics_squiggly_underlines_rendering() {
        let mut view = EditorView::from_str("let x: i32 = \"bad\";\nlet warning_val = 123;\nlet info_note = 456;");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Add 3 diagnostics: Error, Warning, Info
        view.set_diagnostics(vec![
            EditorDiagnostic::error(
                Range::new(Position::new(0, 13), Position::new(0, 18)),
                "mismatched types: expected `i32`, found `&str`",
            )
            .with_source("rust-analyzer")
            .with_code("E0308"),
            EditorDiagnostic::warning(
                Range::new(Position::new(1, 4), Position::new(1, 15)),
                "unused variable: `warning_val`",
            )
            .with_source("rustc")
            .with_code("unused_variables"),
            EditorDiagnostic::info(
                Range::new(Position::new(2, 4), Position::new(2, 13)),
                "consider making this constant",
            ),
        ]);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Verify GPU SDF wavy vector paths exist with the diagnostic colors
        let paths = scene.paths();
        let has_error_wave = paths
            .iter()
            .any(|p| p.color == theme.editor_error_foreground && matches!(p.style, StrokeStyle::Wavy { .. }));
        let has_warning_wave = paths
            .iter()
            .any(|p| p.color == theme.editor_warning_foreground && matches!(p.style, StrokeStyle::Wavy { .. }));
        let has_info_wave = paths
            .iter()
            .any(|p| p.color == theme.editor_info_foreground && matches!(p.style, StrokeStyle::Wavy { .. }));

        assert!(has_error_wave, "Should have rendered red wavy SDF path for error");
        assert!(has_warning_wave, "Should have rendered yellow wavy SDF path for warning");
        assert!(has_info_wave, "Should have rendered blue wavy SDF path for info");
    }

    #[test]
    fn test_editor_view_diagnostics_hover_tooltip_and_dismiss() {
        let mut view = EditorView::from_str("fn main() {\n    let result = unknown_fn();\n}");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        view.set_diagnostics(vec![
            EditorDiagnostic::error(
                Range::new(Position::new(1, 17), Position::new(1, 27)),
                "cannot find function `unknown_fn` in this scope",
            )
            .with_source("rust-analyzer")
            .with_code("E0425"),
        ]);

        // Calculate coordinate of `unknown_fn` on line 1, col 20
        let gutter_w = view.gutter_width(&font);
        let text_area_x = bounds.min_x() + gutter_w + 8.0;
        let target_x = text_area_x + 20.0 * font.char_width;
        let target_y = bounds.min_y() + 1.5 * font.line_height;

        // Hover over the diagnostic span
        let move_over = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: Point::new(target_x, target_y),
        });
        let res = view.handle_event(&move_over, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(view.hovered_diagnostic.is_some());
        let diag = view.hovered_diagnostic.as_ref().unwrap();
        assert_eq!(diag.message, "cannot find function `unknown_fn` in this scope");
        assert_eq!(diag.source.as_deref(), Some("rust-analyzer"));
        assert_eq!(diag.code.as_deref(), Some("E0425"));

        // Render scene with hover active
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("rust-analyzer (E0425)"));
        assert!(scene.contains_text("cannot find function `unknown_fn` in this scope"));

        // Move mouse away to empty area
        let move_away = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: Point::new(bounds.min_x() + 10.0, bounds.min_y() + 500.0),
        });
        view.handle_event(&move_away, bounds);
        assert!(view.hovered_diagnostic.is_none());

        // Hover again and then dismiss via MouseDown
        view.handle_event(&move_over, bounds);
        assert!(view.hovered_diagnostic.is_some());

        let mouse_down = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(target_x, target_y),
            rustcode_platform::render::MouseButton::Left,
        ));
        view.handle_event(&mouse_down, bounds);
        assert!(view.hovered_diagnostic.is_none());
    }

    #[test]
    fn test_editor_view_diagnostics_utf8_char_boundaries_no_panic() {
        // Line with 4-byte UTF-8 emoji at byte indices 6..10
        let mut view = EditorView::from_str("hello 🦀 world;\nlet val = 100;");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Intentionally place diagnostic start/end in the middle of the 4-byte 🦀 character (byte 7)
        view.set_diagnostics(vec![
            EditorDiagnostic::error(
                Range::new(Position::new(0, 7), Position::new(0, 9)),
                "unsupported emoji identifier",
            ),
        ]);

        let mut scene = Scene::new();
        // Rendering must not panic with slice indexing error
        view.render(bounds, &theme, &font, &mut scene);
        let has_error_wave = scene.paths().iter().any(|p| {
            p.color == theme.editor_error_foreground && matches!(p.style, StrokeStyle::Wavy { .. })
        });
        assert!(has_error_wave);
    }

    #[test]
    fn test_editor_view_diagnostic_severity_precedence() {
        let mut view = EditorView::from_str("fn test() { let x = 1; }");
        // Warning first, then Error on same span
        view.set_diagnostics(vec![
            EditorDiagnostic::warning(
                Range::new(Position::new(0, 16), Position::new(0, 17)),
                "unused variable",
            ),
            EditorDiagnostic::error(
                Range::new(Position::new(0, 16), Position::new(0, 17)),
                "type mismatch",
            ),
        ]);

        let diag = view.diagnostic_at_position(Position::new(0, 16)).unwrap();
        assert_eq!(diag.severity, DiagnosticSeverity::Error);
        assert_eq!(diag.message, "type mismatch");
    }

    #[test]
    fn test_editor_view_hover_card_mouse_navigation() {
        let mut view = EditorView::from_str("fn test() { let x = 1; }");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();

        view.set_diagnostics(vec![
            EditorDiagnostic::error(
                Range::new(Position::new(0, 16), Position::new(0, 20)),
                "severe error",
            ),
        ]);

        let gutter_w = view.gutter_width(&font);
        let text_area_x = bounds.min_x() + gutter_w + 8.0;
        let target_x = text_area_x + 18.0 * font.char_width;
        let target_y = bounds.min_y() + 0.5 * font.line_height;

        let move_over = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: Point::new(target_x, target_y),
        });
        view.handle_event(&move_over, bounds);
        assert!(view.hovered_diagnostic.is_some());

        // Calculate card bounds
        let card = EditorView::hover_card_bounds(
            view.hovered_diagnostic.as_ref().unwrap(),
            Point::new(target_x, target_y),
            bounds,
            &font,
        );

        // Move mouse into the card itself (e.g. card center)
        let inside_card = Point::new(card.min_x() + card.width() * 0.5, card.min_y() + card.height() * 0.5);
        let move_inside = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: inside_card,
        });
        let res = view.handle_event(&move_inside, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(view.hovered_diagnostic.is_some(), "Hover card must remain open when mouse moves inside it");
    }

    #[test]
    fn test_editor_view_gutter_breakpoint_toggle_and_render() {
        let mut view = EditorView::from_str("line 1\nline 2\nline 3");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        assert!(!view.has_breakpoint(2));

        // Click in gutter on line 2 (y around line_height * 1.5)
        let gutter_click_x = bounds.min_x() + 10.0;
        let gutter_click_y = bounds.min_y() + font.line_height * 1.5;
        let click = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(gutter_click_x, gutter_click_y),
            rustcode_platform::render::MouseButton::Left,
        ));

        let res = view.handle_event(&click, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(view.has_breakpoint(2));
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::BreakpointToggled {
                line: 2,
                added: true
            })
        );

        // Render and verify red dot quad is pushed
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let red_quad = scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.interactive.debug_icon_breakpoint_fg));
        assert!(red_quad, "Breakpoint red dot must be rendered in the scene");

        // Second click in gutter on line 2 toggles it off
        let res2 = view.handle_event(&click, bounds);
        assert_eq!(res2, EventResult::Consumed);
        assert!(!view.has_breakpoint(2));
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::BreakpointToggled {
                line: 2,
                added: false
            })
        );
    }

    #[test]
    fn test_diff_editor_view_render_and_mode_toggle() {
        use crate::diff::view::DiffEditorView;
        use crate::diff::myers::DiffViewMode;

        let original = "fn test() {\n    let a = 1;\n}";
        let modified = "fn test() {\n    let a = 2;\n    let b = 3;\n}";

        let mut diff_view = DiffEditorView::new("test.rs", original, modified);
        assert_eq!(diff_view.mode, DiffViewMode::SideBySide);
        assert!(diff_view.model.additions > 0);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scene = Scene::new();
        diff_view.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.quads().is_empty());

        // Click toggle mode button
        let btn_bounds = diff_view.header_button_bounds.read().unwrap();
        let click = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(btn_bounds.min_x() + 5.0, btn_bounds.min_y() + 5.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = diff_view.handle_event(&click, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(diff_view.mode, DiffViewMode::Inline);

        // Render inline
        let mut inline_scene = Scene::new();
        diff_view.render(bounds, &theme, &font, &mut inline_scene);
        assert!(!inline_scene.quads().is_empty());
    }

    #[test]
    fn test_piece_table_apply_text_edits_multiple_disjoint() {
        let initial = "fn foo() {\n    let x = 1;\n    let y = 2;\n    x + y\n}\n";
        let mut view = EditorView::from_str(initial);

        // Multiple edits in arbitrary (ascending) order
        let edits = vec![
            RangeEdit::new(Range::new(Position::new(1, 4), Position::new(1, 14)), "let x = 10;"),
            RangeEdit::new(Range::new(Position::new(2, 4), Position::new(2, 14)), "let y = 20;"),
            RangeEdit::new(Range::new(Position::new(3, 4), Position::new(3, 9)), "x * y"),
        ];

        let ok = view.apply_text_edits(&edits);
        assert!(ok);

        let expected = "fn foo() {\n    let x = 10;\n    let y = 20;\n    x * y\n}\n";
        assert_eq!(view.text(), expected);
    }

    #[test]
    fn test_piece_table_apply_text_edits_whole_document() {
        let initial = "line1\nline2\nline3\n";
        let mut view = EditorView::from_str(initial);

        let replacement = "new file content\nformatted perfectly\n";
        let edits = vec![RangeEdit::new(
            Range::new(Position::new(0, 0), Position::new(3, 0)),
            replacement,
        )];

        let ok = view.apply_text_edits(&edits);
        assert!(ok);
        assert_eq!(view.text(), replacement);
    }

    #[test]
    fn test_piece_table_formatting_undo_redo_atomic() {
        let initial = "fn bar(){\nlet a=1;\nlet b=2;\n}\n";
        let mut view = EditorView::from_str(initial);

        let edits = vec![
            RangeEdit::new(Range::new(Position::new(0, 8), Position::new(0, 9)), " {"),
            RangeEdit::new(Range::new(Position::new(1, 0), Position::new(1, 8)), "    let a = 1;"),
            RangeEdit::new(Range::new(Position::new(2, 0), Position::new(2, 8)), "    let b = 2;"),
        ];

        assert!(view.apply_text_edits(&edits));
        let formatted = "fn bar() {\n    let a = 1;\n    let b = 2;\n}\n";
        assert_eq!(view.text(), formatted);

        // Single undo reverts entire format transaction atomically
        assert!(view.undo());
        assert_eq!(view.text(), initial);

        // Single redo restores entire format transaction atomically
        assert!(view.redo());
        assert_eq!(view.text(), formatted);
    }

    #[test]
    fn test_piece_table_apply_text_edits_multibyte_emoji_lsp_offset() {
        let initial = "let s = \"🦀abc\";\n";
        let mut view = EditorView::from_str(initial);

        // In LSP UTF-16 code units:
        // "let s = \"" is 9 code units.
        // '🦀' is 2 code units (indices 9..11, 4 UTF-8 bytes 9..13).
        // "abc" starts at column 11 and ends at column 14 (3 UTF-8 bytes 13..16).
        let edits = vec![RangeEdit::new(
            Range::new(Position::new(0, 11), Position::new(0, 14)),
            "xyz",
        )];

        assert!(view.apply_text_edits(&edits));
        let expected = "let s = \"🦀xyz\";\n";
        assert_eq!(view.text(), expected);

        // Undo atomically restores
        assert!(view.undo());
        assert_eq!(view.text(), initial);

        // Redo restores
        assert!(view.redo());
        assert_eq!(view.text(), expected);
    }

    #[test]
    fn test_piece_table_apply_text_edits_multibyte_no_trailing_newline() {
        let initial = "Hello 🦀";
        let mut view = EditorView::from_str(initial);

        // Replace '🦀' at col 6..8 with "World 🚀"
        let edits = vec![RangeEdit::new(
            Range::new(Position::new(0, 6), Position::new(0, 8)),
            "World 🚀",
        )];

        assert!(view.apply_text_edits(&edits));
        assert_eq!(view.text(), "Hello World 🚀");

        assert!(view.undo());
        assert_eq!(view.text(), initial);
    }

    #[test]
    fn test_piece_table_apply_text_edits_cjk_lsp_offset() {
        let initial = "let msg = \"你好世界\";\n";
        let mut view = EditorView::from_str(initial);

        // "let msg = \"" is 11 ASCII chars.
        // "你好" is 2 CJK characters = 2 UTF-16 code units (cols 11..13, 6 UTF-8 bytes 11..17).
        // "世界" is 2 CJK characters = 2 UTF-16 code units (cols 13..15, 6 UTF-8 bytes 17..23).
        let edits = vec![RangeEdit::new(
            Range::new(Position::new(0, 13), Position::new(0, 15)),
            "RustCode 🦀",
        )];

        assert!(view.apply_text_edits(&edits));
        let expected = "let msg = \"你好RustCode 🦀\";\n";
        assert_eq!(view.text(), expected);

        assert!(view.undo());
        assert_eq!(view.text(), initial);
    }

    #[test]
    fn test_minimap_rect_and_toggle() {
        let mut view = EditorView::from_str("fn main() {}\nlet x = 1;");
        let wide = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let narrow = Rect::from_xywh(0.0, 0.0, 150.0, 600.0);

        assert!(view.minimap_enabled);
        let mm = view.minimap_rect(wide).unwrap();
        // The minimap stops at the scrollbar, which holds the overview ruler.
        assert_eq!(mm.min_x(), 704.0);
        assert_eq!(mm.max_x(), 788.0);
        assert_eq!(mm.width(), 84.0);
        assert!(view.minimap_rect(narrow).is_none());

        view.minimap_dragging = true;
        view.set_minimap_enabled(false);
        assert!(!view.minimap_enabled);
        assert!(!view.minimap_dragging);
        assert!(view.minimap_rect(wide).is_none());
    }

    #[test]
    fn test_minimap_render_clip_and_diagnostics() {
        use rustcode_platform::render::SceneNode;

        let content = "pub fn hello_world() -> usize { 42 }\n".repeat(120);
        let mut view = EditorView::from_str(&content);
        let registry = GrammarRegistry::default();
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);
        view.set_diagnostics(vec![EditorDiagnostic::new(
            Range::new(Position::new(10, 0), Position::new(10, 5)),
            DiagnosticSeverity::Error,
            "Sample error",
        )]);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        let mm_rect = view.minimap_rect_with_gutter(bounds, view.gutter_width(&font)).unwrap();
        let has_code_clip = scene.nodes().iter().any(|n| match n {
            SceneNode::PushClip(r) => (r.max_x() - mm_rect.min_x()).abs() < 0.01 && r.min_x() > 0.0,
            _ => false,
        });
        assert!(has_code_clip, "Expected PushClip excluding minimap_rect");

        let minimap_quads: Vec<_> = scene
            .quads()
            .into_iter()
            .filter(|q| q.bounds.min_x() >= mm_rect.min_x() - 0.1)
            .collect();
        assert!(
            minimap_quads.len() > 5,
            "Expected background, slider, code blocks, diagnostic tick, and cursor indicator in minimap"
        );

        let has_error_tick = minimap_quads
            .iter()
            .any(|q| q.background == Some(theme.interactive.minimap_error_highlight));
        assert!(has_error_tick, "Expected diagnostic error tick in minimap");

        // Disabling minimap removes minimap quads (only the right-edge vertical scrollbar remains) and code clip expands to full width
        view.set_minimap_enabled(false);
        let mut disabled_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut disabled_scene);
        let disabled_has_full_clip = disabled_scene.nodes().iter().any(|n| match n {
            SceneNode::PushClip(r) => (r.max_x() - bounds.max_x()).abs() < 0.01 && r.min_x() > 0.0,
            _ => false,
        });
        assert!(disabled_has_full_clip, "Expected code PushClip to expand to full width when minimap is disabled");
        let vtrack = view.vertical_scrollbar_rect(bounds, view.gutter_width(&font));
        let disabled_mm_quads = disabled_scene
            .quads()
            .into_iter()
            .filter(|q| {
                q.bounds.min_x() >= mm_rect.min_x() - 0.1
                    && vtrack.is_none_or(|vt| q.bounds.min_x() < vt.min_x() - 0.1)
            })
            .count();
        assert_eq!(disabled_mm_quads, 0);
    }

    #[test]
    fn test_minimap_mouse_click_drag_wheel_do_not_move_cursor() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{MouseButton, MouseEvent, MouseMoveEvent, ScrollEvent};

        let content: String = (0..200).map(|i| format!("let line_{} = {};\n", i, i)).collect();
        let mut view = EditorView::from_str(&content);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let mm = view.minimap_rect(bounds).unwrap();
        let initial_pos = view.primary_position();
        assert_eq!(initial_pos, Position::new(0, 0));

        // MouseDown near bottom of minimap
        let down = InputEvent::MouseDown(MouseEvent {
            position: Point::new(mm.min_x() + 20.0, mm.max_y() - 20.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(view.handle_event(&down, bounds), EventResult::Consumed);
        assert!(view.minimap_dragging);
        assert!(view.scroll_top > 50.0);
        assert_eq!(view.primary_position(), initial_pos);

        // Drag upward
        let prev_scroll = view.scroll_top;
        let drag = InputEvent::MouseMove(MouseMoveEvent {
            position: Point::new(mm.min_x() - 10.0, mm.min_y() + 20.0),
        });
        assert_eq!(view.handle_event(&drag, bounds), EventResult::Consumed);
        assert!(view.scroll_top < prev_scroll);
        assert_eq!(view.primary_position(), initial_pos);

        // MouseUp ends drag
        let up = InputEvent::MouseUp(MouseEvent {
            position: Point::new(mm.min_x() - 10.0, mm.min_y() + 20.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(view.handle_event(&up, bounds), EventResult::Consumed);
        assert!(!view.minimap_dragging);

        // ScrollWheel inside minimap scrolls without moving cursor
        let scroll_before = view.scroll_top;
        let wheel = InputEvent::ScrollWheel(ScrollEvent {
            position: Point::new(mm.min_x() + 10.0, mm.min_y() + 50.0),
            delta_x: 0.0,
            delta_y: -100.0,
            modifiers: Modifiers::default(),
        });
        assert_eq!(view.handle_event(&wheel, bounds), EventResult::Consumed);
        assert!(view.scroll_top > scroll_before);
        assert_eq!(view.primary_position(), initial_pos);
    }

    #[test]
    fn test_editor_accessibility_node_with_and_without_minimap() {
        let mut doc = TextDocument::new(
            "fn main() {}\nlet a = 1;",
            Some(std::path::PathBuf::from("/workspace/src/main.rs")),
            Some("rust"),
        );
        doc.is_dirty = true;

        let mut view = EditorView::from_str("").with_document(Arc::new(RwLock::new(doc)));
        view.set_primary_position(Position::new(1, 4));
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let font = FontMetrics::default_monospace();

        let node = view.accessibility_node("ed.1", bounds, &font);
        assert_eq!(node.role, AccessibleRole::TextEditor);
        assert_eq!(node.name, "main.rs");
        assert!(node.state.focused);
        let desc = node.description.as_deref().unwrap();
        assert!(desc.contains("Ln 2, Col 5"));
        assert!(desc.contains("rust"));
        assert!(desc.contains("modified"));
        assert_eq!(node.children.len(), 1);
        assert_eq!(node.children[0].role, AccessibleRole::ScrollBar);
        assert_eq!(node.children[0].name, "Minimap");

        view.set_minimap_enabled(false);
        let node_no_mm = view.accessibility_node("ed.1", bounds, &font);
        assert!(node_no_mm.children.is_empty());
    }

    #[test]
    fn test_minimap_render_does_not_poison_multiline_comment_cache_on_scroll() {
        let mut lines = Vec::new();
        for i in 0..5 {
            lines.push(format!("let before_{} = {};", i, i));
        }
        lines.push("/* start multiline block comment".to_string());
        for i in 6..220 {
            if i % 5 == 0 {
                lines.push(String::new());
            } else if i % 7 == 0 {
                lines.push("   ".to_string());
            } else {
                lines.push(format!("comment body line {}", i));
            }
        }
        lines.push("end multiline block comment */".to_string());
        lines.push("let after_comment = 42;".to_string());
        let content = lines.join("\n");

        let mut view = EditorView::from_str(&content);
        let registry = GrammarRegistry::default();
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc.clone(), &registry);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Render at scroll_top = 0.0 with minimap enabled (sample_step > 1 and blank lines present)
        let mut scene1 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene1);

        // Scroll down into the middle of the block comment (past initial viewport and blank lines)
        view.scroll_top = 150.0;
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);

        let comment_color =
            SyntaxHighlighter::resolve_color(&theme_svc, crate::SyntaxScope::CommentBlock);
        let gutter_w = view.gutter_width(&font);
        let target_y = bounds.min_y() + (151.0 - view.scroll_top) * font.line_height;
        let line_151_runs: Vec<_> = scene2
            .glyph_runs()
            .into_iter()
            .filter(|g| (g.origin.y - target_y).abs() < 0.5 && g.origin.x >= bounds.min_x() + gutter_w)
            .collect();
        assert!(!line_151_runs.is_empty(), "expected rendered glyph runs for line 151");
        assert!(
            line_151_runs.iter().all(|g| g.color == comment_color),
            "expected CommentBlock color on scrolled multiline comment, got {:?}",
            line_151_runs.iter().map(|g| (&g.text, g.color)).collect::<Vec<_>>()
        );

        let guard = view.syntax_highlighter.lock();
        let hl = guard.as_ref().unwrap();
        assert_eq!(hl.cache_len(), lines.len());
    }

    #[test]
    fn test_code_glyph_runs_horizontally_culled_before_minimap_rect() {
        use rustcode_platform::render::SceneNode;

        let long_rust = format!("let very_long_variable_name = \"{}\"; // trailing comment", "x".repeat(180));
        let long_plain = "a".repeat(220);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for (lang, text) in [("rust", long_rust), ("plaintext", long_plain)] {
            let mut view = EditorView::from_str(&text);
            let registry = GrammarRegistry::default();
            let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
            view.set_language(lang, theme_svc, &registry);

            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);

            let mm_rect = view
                .minimap_rect_with_gutter(bounds, view.gutter_width(&font))
                .unwrap();

            let mut push_clips = 0usize;
            let mut pop_clips = 0usize;
            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(_) => push_clips += 1,
                    SceneNode::PopClip => pop_clips += 1,
                    SceneNode::GlyphRun(run) => {
                        assert!(
                            run.origin.x < mm_rect.min_x(),
                            "lang={} emitted GlyphRun origin inside minimap: {:?}",
                            lang,
                            run
                        );
                        assert!(
                            run.bounds.max_x() <= mm_rect.min_x(),
                            "lang={} emitted GlyphRun overlapping minimap: {:?} (mm_rect.min_x={})",
                            lang,
                            run,
                            mm_rect.min_x()
                        );
                    }
                    _ => {}
                }
            }
            assert_eq!(push_clips, pop_clips, "unbalanced clip stack for {}", lang);

            let mm_hits = scene.hit_test(Point::new(mm_rect.min_x() + 20.0, 5.0));
            assert!(
                !mm_hits.iter().any(|n| matches!(n, SceneNode::GlyphRun(_))),
                "scene.hit_test inside minimap_rect returned GlyphRun for {}",
                lang
            );
        }

        // Strict <= mm_rect.min_x() (0 ULP slack) under fractional origins, widths, and scroll_left
        let mut view = EditorView::from_str(&"let x = \"🦀αβγ\".repeat(50);".repeat(2));
        let registry = GrammarRegistry::default();
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);
        for origin_x in [0.0_f32, 10.3, 217.7] {
            for width in [300.0_f32, 513.7, 799.3] {
                for scroll_left in [0.0_f32, 0.5, 23.3] {
                    view.scroll_left = scroll_left;
                    let frac_bounds = Rect::from_xywh(origin_x, 0.0, width, 200.0);
                    let mut scene = Scene::new();
                    view.render(frac_bounds, &theme, &font, &mut scene);
                    let mm_rect = view
                        .minimap_rect_with_gutter(frac_bounds, view.gutter_width(&font))
                        .unwrap();
                    for node in scene.nodes() {
                        if let SceneNode::GlyphRun(run) = node {
                            assert!(
                                run.origin.x < mm_rect.min_x(),
                                "origin.x >= mm_rect.min_x() at origin_x={}, width={}, scroll_left={}",
                                origin_x,
                                width,
                                scroll_left
                            );
                            assert!(
                                run.bounds.max_x() <= mm_rect.min_x(),
                                "bounds.max_x()={} > mm_rect.min_x()={} at origin_x={}, width={}, scroll_left={}",
                                run.bounds.max_x(),
                                mm_rect.min_x(),
                                origin_x,
                                width,
                                scroll_left
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn test_editor_render_short_height_minimap_no_panic() {
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let single_line = "fn main() { println!(\"short height\"); }";
        let compressed_lines: String = (0..300).map(|i| format!("let line_{} = {};\n", i, i)).collect();

        for (label, content) in [("single_line", single_line), ("compressed_300", compressed_lines.as_str())] {
            let view = EditorView::from_str(content);
            for height in [0.0_f32, 0.5, 10.0, 14.0, 15.9] {
                let bounds = Rect::from_xywh(0.0, 0.0, 800.0, height);
                let mut scene = Scene::new();
                view.render(bounds, &theme, &font, &mut scene);
                assert!(
                    !scene.quads().is_empty() || height <= 0.0,
                    "expected rendered quads for {} at height={}",
                    label,
                    height
                );
            }
        }
    }

    #[test]
    fn test_editor_render_and_helpers_non_finite_bounds_no_panic_no_nan() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{MouseButton, MouseEvent, SceneNode, Size};

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let compressed_lines: String = (0..300).map(|i| format!("let line_{} = {};\n", i, i)).collect();

        let bad_bounds = [
            Rect::from_xywh(0.0, 0.0, 800.0, f32::INFINITY),
            Rect::new(Point::zero(), Size::new(800.0, f32::NAN)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 600.0),
            Rect::new(Point::zero(), Size::new(f32::NAN, 600.0)),
            Rect::from_xywh(f32::NAN, 0.0, 800.0, 600.0),
            Rect::from_xywh(0.0, f32::NEG_INFINITY, 800.0, 600.0),
            Rect::new(Point::new(f32::MAX, f32::MAX), Size::new(f32::MAX, f32::MAX)),
        ];

        for content in ["", "fn main() {}", compressed_lines.as_str()] {
            for scroll_top in [0.0_f32, 5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut view = EditorView::from_str(content);
                view.scroll_top = scroll_top;
                view.scroll_left = f32::NAN;

                for &bounds in &bad_bounds {
                    let mut scene = Scene::new();
                    view.render(bounds, &theme, &font, &mut scene);

                    let mut clip_depth = 0isize;
                    for node in scene.nodes() {
                        match node {
                            SceneNode::PushClip(r) => {
                                clip_depth += 1;
                                assert!(r.is_finite(), "non-finite clip: {:?}", r);
                            }
                            SceneNode::PopClip => {
                                clip_depth -= 1;
                                assert!(clip_depth >= 0, "clip underflow");
                            }
                            SceneNode::Quad(q) => {
                                assert!(q.bounds.is_finite(), "non-finite quad: {:?}", q.bounds);
                            }
                            SceneNode::GlyphRun(g) => {
                                assert!(g.origin.x.is_finite() && g.origin.y.is_finite());
                                assert!(g.bounds.is_finite(), "non-finite glyph: {:?}", g.bounds);
                            }
                            SceneNode::Shadow(s) => {
                                assert!(s.bounds.is_finite());
                            }
                            SceneNode::RoundedShadow(rs) => {
                                assert!(rs.shadow.bounds.is_finite());
                            }
                            SceneNode::Image(img) => {
                                assert!(img.bounds.is_finite());
                            }
                            SceneNode::Path(p) => {
                                assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                            }
                            SceneNode::PushTransform(t) => {
                                assert!(t.m.iter().all(|v| v.is_finite()));
                            }
                            SceneNode::PopTransform => {}
                        }
                    }
                    assert_eq!(clip_depth, 0, "unbalanced clip stack");
                    assert!(scene.quads().is_empty(), "expected 0 quads for non-finite bounds {:?}", bounds);
                    assert!(scene.glyph_runs().is_empty(), "expected 0 glyphs for non-finite bounds {:?}", bounds);

                    assert!(view.minimap_rect_with_gutter(bounds, view.gutter_width(&font)).is_none());

                    let acc = view.accessibility_node("ed.bad", bounds, &font);
                    assert!(acc.bounds.is_finite());

                    let down = InputEvent::MouseDown(MouseEvent {
                        position: Point::new(10.0, 10.0),
                        button: MouseButton::Left,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    });
                    assert_eq!(view.handle_event(&down, bounds), EventResult::Ignored);
                }
            }
        }

        // Non-finite FontMetrics also must not emit NaN/Inf or panic
        let view = EditorView::from_str("fn main() {}");
        let valid_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        for bad_font in [
            FontMetrics {
                line_height: 0.0,
                ..font.clone()
            },
            FontMetrics {
                line_height: f32::NAN,
                ..font.clone()
            },
            FontMetrics {
                char_width: f32::INFINITY,
                ..font.clone()
            },
        ] {
            let gw = view.gutter_width(&bad_font);
            assert!(gw.is_finite() && gw >= 48.0);
            let mut scene = Scene::new();
            view.render(valid_bounds, &theme, &bad_font, &mut scene);
            for q in scene.quads() {
                assert!(q.bounds.is_finite());
            }
        }
    }

    #[test]
    fn test_editor_render_extreme_scroll_and_font_metrics_no_inf_and_squiggly_bounded() {
        use rustcode_platform::render::SceneNode;

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let compressed_lines: String = (0..300).map(|i| format!("let line_{} = {};\n", i, i)).collect();

        let assert_scene_valid = |scene: &Scene, label: &str| {
            let mut clip_depth = 0isize;
            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(r) => {
                        clip_depth += 1;
                        assert!(r.is_finite(), "{}: non-finite PushClip: {:?}", label, r);
                    }
                    SceneNode::PopClip => {
                        clip_depth -= 1;
                        assert!(clip_depth >= 0, "{}: clip stack underflow", label);
                    }
                    SceneNode::Quad(q) => {
                        assert!(q.bounds.is_finite(), "{}: non-finite Quad: {:?}", label, q.bounds);
                    }
                    SceneNode::GlyphRun(g) => {
                        assert!(
                            g.origin.x.is_finite() && g.origin.y.is_finite(),
                            "{}: non-finite GlyphRun origin: {:?}",
                            label,
                            g.origin
                        );
                        assert!(g.bounds.is_finite(), "{}: non-finite GlyphRun bounds: {:?}", label, g.bounds);
                    }
                    SceneNode::Shadow(s) => {
                        assert!(s.bounds.is_finite(), "{}: non-finite Shadow: {:?}", label, s.bounds);
                    }
                    SceneNode::RoundedShadow(rs) => {
                        assert!(rs.shadow.bounds.is_finite(), "{}: non-finite RoundedShadow", label);
                    }
                    SceneNode::Image(img) => {
                        assert!(img.bounds.is_finite(), "{}: non-finite Image: {:?}", label, img.bounds);
                    }
                    SceneNode::Path(p) => {
                        assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                    }
                    SceneNode::PushTransform(t) => {
                        assert!(t.m.iter().all(|v| v.is_finite()));
                    }
                    SceneNode::PopTransform => {}
                }
            }
            assert_eq!(clip_depth, 0, "{}: unbalanced clip stack", label);
        };

        // 1. Extreme finite scroll_top = 1e38, scroll_left = 1e38, font.line_height = 1e38, font.char_width = 1e38
        for content in ["", "let x = 1;", compressed_lines.as_str()] {
            for (scroll_top, scroll_left, test_font) in [
                (1e38_f32, 0.0_f32, font.clone()),
                (0.0_f32, 1e38_f32, font.clone()),
                (1e38_f32, 1e38_f32, font.clone()),
                (
                    5.0_f32,
                    0.0_f32,
                    FontMetrics {
                        line_height: 1e38,
                        ..font.clone()
                    },
                ),
                (
                    0.0_f32,
                    10.0_f32,
                    FontMetrics {
                        char_width: 1e38,
                        ..font.clone()
                    },
                ),
                (
                    5.0_f32,
                    10.0_f32,
                    FontMetrics {
                        line_height: 2e38,
                        char_width: 2e38,
                        ..font.clone()
                    },
                ),
            ] {
                let mut view = EditorView::from_str(content);
                view.scroll_top = scroll_top;
                view.scroll_left = scroll_left;
                view.toggle_breakpoint(1);
                view.set_execution_line(Some(1));
                view.cursor_state.primary_mut().anchor = Position::new(0, 0);
                view.cursor_state.primary_mut().active = Position::new(0, 4);
                let diag = EditorDiagnostic::error(
                    crate::cursor::Range::new(Position::new(0, 0), Position::new(0, 4)),
                    "err",
                );
                view.set_diagnostics(vec![diag.clone()]);
                view.hovered_diagnostic = Some(diag);
                view.hover_position = Some(Point::new(100.0, 100.0));
                view.autocomplete.show(
                    vec![CompletionItem::new("println!")],
                    Position::new(0, 0),
                    None,
                );

                let mut scene = Scene::new();
                view.render(bounds, &theme, &test_font, &mut scene);
                assert_scene_valid(
                    &scene,
                    &format!(
                        "len={} st={} sl={} lh={} cw={}",
                        content.len(),
                        scroll_top,
                        scroll_left,
                        test_font.line_height,
                        test_font.char_width
                    ),
                );
            }
        }

        // 2. render_squiggly_wave precision-loss hang & clipping regression
        let mut view = EditorView::from_str("let x = 1;");
        view.set_diagnostics(vec![EditorDiagnostic::error(
            crate::cursor::Range::new(Position::new(0, 0), Position::new(0, 4)),
            "squiggly precision stress",
        )]);
        for cw in [1e7_f32, 1e38_f32] {
            let big_cw_font = FontMetrics {
                char_width: cw,
                ..font.clone()
            };
            let mut scene = Scene::new();
            view.render(bounds, &theme, &big_cw_font, &mut scene);
            assert_scene_valid(&scene, &format!("squiggly cw={}", cw));
            assert!(scene.quads().len() < 10_000, "unbounded quads emitted for cw={}", cw);
        }

        // Direct precision-loss check:
        // - at 3.4e7 (between 2^25 and 2^26, ULP=4), MAX_SQUIGGLY_SEGMENTS bounds output
        // - at 7.0e7 (>= 2^26, ULP=8), cur_x + 3.0 == cur_x breaks immediately
        let mut mid_scene = Scene::new();
        render_squiggly_wave(
            &mut mid_scene,
            3.4e7,
            3.5e7,
            100.0,
            theme.editor_error_foreground,
        );
        assert!(mid_scene.quads().len() <= 4096);
        for q in mid_scene.quads() {
            assert!(q.bounds.is_finite());
        }

        let mut direct_scene = Scene::new();
        render_squiggly_wave(
            &mut direct_scene,
            7.0e7,
            7.1e7,
            100.0,
            theme.editor_error_foreground,
        );
        assert!(direct_scene.quads().len() <= 1);
        for q in direct_scene.quads() {
            assert!(q.bounds.is_finite());
        }
    }

    #[test]
    fn test_editor_render_with_autocomplete_doc_extreme_bounds_and_line_height_finite() {
        use rustcode_platform::render::SceneNode;

        let mut view = EditorView::from_str("let x = foo.cl;");
        view.cursor_state.set_primary(Position::new(0, 14));
        view.autocomplete.show_documentation = true;
        view.autocomplete.show(
            vec![
                CompletionItem::new("clone")
                    .with_kind(CompletionItemKind::Method)
                    .with_detail("fn(&self) -> Self")
                    .with_doc("Returns a duplicate of the value.\nSecond doc line."),
            ],
            Position::new(0, 12),
            Some('.'),
        );

        let theme = WorkbenchThemeStyles::dark_default();
        let base_font = FontMetrics::default_monospace();

        for (bounds, line_height) in [
            (Rect::from_xywh(0.0, 2.5e38, 800.0, 0.9e38), 1e38_f32),
            (Rect::from_xywh(0.0, 0.0, f32::MAX, f32::MAX), 2.5e38_f32),
            (Rect::from_xywh(1e38, 1e38, 1e38, 1e38), 2.5e38_f32),
        ] {
            let font = FontMetrics {
                line_height,
                ..base_font.clone()
            };
            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);

            let mut clip_depth = 0isize;
            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(r) => {
                        clip_depth += 1;
                        assert!(r.is_finite(), "non-finite PushClip: {:?}", r);
                    }
                    SceneNode::PopClip => {
                        clip_depth -= 1;
                        assert!(clip_depth >= 0, "clip stack underflow");
                    }
                    SceneNode::Quad(q) => {
                        assert!(q.bounds.is_finite(), "non-finite Quad: {:?}", q.bounds);
                    }
                    SceneNode::Shadow(s) => {
                        assert!(s.bounds.is_finite(), "non-finite Shadow: {:?}", s.bounds);
                    }
                    SceneNode::GlyphRun(g) => {
                        assert!(
                            g.origin.x.is_finite() && g.origin.y.is_finite(),
                            "non-finite GlyphRun origin: {:?}",
                            g.origin
                        );
                        assert!(
                            g.bounds.is_finite(),
                            "non-finite GlyphRun bounds: {:?}",
                            g.bounds
                        );
                    }
                    SceneNode::RoundedShadow(rs) => {
                        assert!(rs.shadow.bounds.is_finite());
                    }
                    SceneNode::Image(img) => {
                        assert!(img.bounds.is_finite());
                    }
                    SceneNode::Path(p) => {
                        assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                    }
                    SceneNode::PushTransform(t) => {
                        assert!(t.m.iter().all(|v| v.is_finite()));
                    }
                    SceneNode::PopTransform => {}
                }
            }
            assert_eq!(clip_depth, 0, "unbalanced clip stack");
        }
    }

    #[test]
    fn test_editor_view_code_folding_gutter_render_and_navigation() {
        let src = "fn alpha() {\n    let a = 1;\n    let b = 2;\n}\nfn beta() {\n    let c = 3;\n}";
        let mut view = EditorView::from_str(src);
        let registry = GrammarRegistry::default();
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let arrow = |name: &str| rustcode_platform::render::codicon(name).unwrap().to_string();
        let (expanded, collapsed) = (arrow("chevron-down"), arrow("chevron-right"));

        // Render unfolded -> the arrow shows only while the pointer is over the gutter
        let mut resting = Scene::new();
        view.render(bounds, &theme, &font, &mut resting);
        assert!(!resting.contains_text(&expanded));
        view.handle_event(
            &InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
                position: Point::new(bounds.min_x() + 4.0, bounds.min_y() + font.line_height * 3.5),
            }),
            bounds,
        );
        let mut scene1 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene1);
        assert!(scene1.contains_text(&expanded));
        assert!(scene1.contains_text("let a = 1;"));
        assert!(scene1.contains_text("let b = 2;"));

        // Click fold chevron on line 0 (right edge of gutter)
        let gutter_w = view.gutter_width(&font);
        let fold_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(bounds.min_x() + gutter_w - 8.0, bounds.min_y() + font.line_height * 0.5),
            rustcode_platform::render::MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&fold_click, bounds), EventResult::Consumed);
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::FoldToggled {
                line: 0,
                collapsed: true,
            })
        );
        assert!(view.folding_model.is_collapsed(0));

        for (setting, shows) in
            [(FoldingControls::Always, true), (FoldingControls::Never, false)]
        {
            let mut other = EditorView::from_str(src);
            other.set_language(
                "rust",
                rustcode_platform::theme::ThemeService::default_dark_theme(),
                &registry,
            );
            other.folding_controls = setting;
            let mut scene = Scene::new();
            other.render(bounds, &theme, &font, &mut scene);
            assert_eq!(scene.contains_text(&expanded), shows, "{setting:?}");
        }

        // Render folded -> shows the arrow, " ...", hides lines 1..=3, keeps line 4 ("fn beta() {") visible
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        assert!(scene2.contains_text(&collapsed));
        assert!(scene2.contains_text(" ..."));
        assert!(!scene2.contains_text("let a = 1;"));
        assert!(!scene2.contains_text("let b = 2;"));
        assert!(scene2.contains_text("fn beta() {"));

        // Left-margin click on line 4 still toggles breakpoint without touching fold
        let line4_row_y = bounds.min_y() + font.line_height * 1.5; // visual row 1 is line 4
        let bp_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(bounds.min_x() + 10.0, line4_row_y),
            rustcode_platform::render::MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&bp_click, bounds), EventResult::Consumed);
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::BreakpointToggled {
                line: 5,
                added: true,
            })
        );

        // Cursor down from line 0 skips folded lines 1..=3 and lands on line 4
        view.set_primary_position(Position::new(0, 0));
        view.move_cursor_down(false);
        assert_eq!(view.primary_position().line, 4);
        view.move_cursor_up(false);
        assert_eq!(view.primary_position().line, 0);

        // Second fold chevron click unfolds line 0
        assert_eq!(view.handle_event(&fold_click, bounds), EventResult::Consumed);
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::FoldToggled {
                line: 0,
                collapsed: false,
            })
        );
        assert!(!view.folding_model.is_collapsed(0));

        // fold_at_cursor while inside inner line clamps cursor to header line
        view.set_primary_position(Position::new(2, 6));
        assert!(view.fold_at_cursor());
        assert!(view.folding_model.is_collapsed(0));
        assert_eq!(view.primary_position().line, 0);
        assert!(view.unfold_at_cursor());
        assert!(!view.folding_model.is_collapsed(0));
    }

    #[test]
    fn test_editor_view_soft_word_wrap_layout_render_and_hit_testing() {
        let long_line = "alpha bravo charlie delta echo foxtrot";
        let mut view = EditorView::from_str(&format!("{}\nsecond", long_line))
            .with_minimap(false)
            .with_word_wrap(WordWrapMode::WordWrapColumn)
            .with_word_wrap_column(16);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Add diagnostic on wrapped portion ("delta" starts at col 20)
        view.set_diagnostics(vec![EditorDiagnostic::new(
            Range::new(Position::new(0, 20), Position::new(0, 25)),
            DiagnosticSeverity::Warning,
            "Wrapped diag",
        )]);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Gutter line number "1" appears only once even though line 0 wrapped into multiple rows
        let gutter_w = view.gutter_width(&font);
        let line1_nums: Vec<_> = scene
            .glyph_runs()
            .into_iter()
            .filter(|g| g.text == "1" && g.origin.x < bounds.min_x() + gutter_w)
            .collect();
        assert_eq!(line1_nums.len(), 1);

        // Line 2 ("second") is pushed down past the wrapped segments of line 0
        let line2_num = scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text == "2" && g.origin.x < bounds.min_x() + gutter_w)
            .unwrap();
        assert!(line2_num.origin.y >= bounds.min_y() + font.line_height * 2.0);

        // Clicking on visual row 1 ("charlie delta ") places cursor on buffer line 0 at column > 10
        let click_row1 = InputEvent::MouseDown(MouseEvent::new(
            Point::new(
                bounds.min_x() + gutter_w + 8.0 + 2.0 * font.char_width,
                bounds.min_y() + font.line_height * 1.5,
            ),
            rustcode_platform::render::MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click_row1, bounds), EventResult::Consumed);
        assert_eq!(view.primary_position().line, 0);
        assert!(view.primary_position().column >= 12);

        // Test WordWrapMode::On wraps to narrow viewport & preserves state on idempotent set
        view.set_word_wrap(WordWrapMode::On);
        view.scroll_top = 1.0;
        let saved_pos = view.primary_position();
        view.set_word_wrap(WordWrapMode::On);
        view.set_word_wrap_column(16);
        assert_eq!(view.scroll_top, 1.0);
        assert_eq!(view.primary_position(), saved_pos);

        // Bounded mode uses min(viewport_cols, word_wrap_column)
        let narrow_bounds = Rect::from_xywh(0.0, 0.0, 160.0, 300.0);
        view.set_word_wrap(WordWrapMode::Bounded);
        view.set_word_wrap_column(80);
        let eff = view
            .effective_wrap_columns(narrow_bounds, gutter_w, &font)
            .unwrap();
        assert!((1..80).contains(&eff));
    }

    #[test]
    fn test_editor_view_multi_cursor_editing_ctrl_d_alt_up_down_and_escape() {
        let mut view = EditorView::from_str("🦀 foo bar\nfoo baz\nfoofoo");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Place cursor at "foo" on line 0 (after "🦀 " -> UTF-16 col 3)
        view.set_primary_position(Position::new(0, 4));

        // 1. First Ctrl+D selects "foo" on line 0 (UTF-16 cols 3..6)
        let ctrl_d = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('d'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(view.handle_event(&ctrl_d, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 1);
        assert_eq!(
            view.cursor_state.primary(),
            &Selection::new(Position::new(0, 3), Position::new(0, 6))
        );

        // 2. Ctrl+D three more times selects line 1 "foo" and BOTH adjacent "foo"s in "foofoo"
        assert_eq!(view.handle_event(&ctrl_d, bounds), EventResult::Consumed);
        assert_eq!(view.handle_event(&ctrl_d, bounds), EventResult::Consumed);
        assert_eq!(view.handle_event(&ctrl_d, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 4);

        // 3. Replace all 4 occurrences atomically with "qux"
        view.insert_text("qux");
        assert_eq!(view.text(), "🦀 qux bar\nqux baz\nquxqux");
        assert_eq!(view.cursor_state.selections.len(), 4);

        // 4. Single atomic undo restores all 4 occurrences and their selections
        assert!(view.undo());
        assert_eq!(view.text(), "🦀 foo bar\nfoo baz\nfoofoo");
        assert_eq!(view.cursor_state.selections.len(), 4);

        // 5. Escape collapses secondary cursors when multiple cursors exist
        let esc_collapse = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Escape,
            Modifiers::none(),
        ));
        assert_eq!(view.handle_event(&esc_collapse, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 1);
        view.set_primary_position(Position::new(0, 3));
        let ctrl_alt_down = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowDown,
            Modifiers {
                ctrl: true,
                shift: false,
                alt: true,
                meta: false,
            },
        ));
        let ctrl_alt_up = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowUp,
            Modifiers {
                ctrl: true,
                shift: false,
                alt: true,
                meta: false,
            },
        ));
        assert_eq!(view.handle_event(&ctrl_alt_down, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 2);
        // Ctrl+Alt+Up from {(0,3), (1,3)} inserts (0,3) which deduplicates with existing (0,3)
        assert_eq!(view.handle_event(&ctrl_alt_up, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 2);

        // Ctrl+Alt+Down from {(0,3), (1,3)} adds line 2 -> 3 cursors across lines 0, 1, 2
        assert_eq!(view.handle_event(&ctrl_alt_down, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 3);

        // Escape clears secondary cursors, then Ctrl+Alt+Up from line 2 adds upward
        let esc_check = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Escape,
            Modifiers::none(),
        ));
        assert_eq!(view.handle_event(&esc_check, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 1);
        view.set_primary_position(Position::new(2, 3));
        assert_eq!(view.handle_event(&ctrl_alt_up, bounds), EventResult::Consumed);
        assert_eq!(view.handle_event(&ctrl_alt_up, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 3);

        // Multi-cursor backspace at mixed positions (including offset 0 collision)
        view.move_cursor_home(false);
        view.insert_text("// ");
        assert_eq!(view.text(), "// 🦀 foo bar\n// foo baz\n// foofoo");
        view.delete_backwards();
        assert_eq!(view.text(), "//🦀 foo bar\n//foo baz\n//foofoo");

        // Escape clears secondary cursors
        let esc = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Escape,
            Modifiers::none(),
        ));
        assert_eq!(view.handle_event(&esc, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 1);
    }

    #[test]
    fn test_editor_view_regression_multicursor_undo_redo_and_external_fallback() {
        // probe_1b: Multi-cursor undo/redo restores primary & secondary selections
        let mut view = EditorView::from_str("alpha 🦀\nbeta 世\ngamma 🚀");
        view.set_primary_position(Position::new(0, 8));
        view.cursor_state
            .add_selection(Selection::cursor(Position::new(2, 8)));
        view.insert_text("!");
        assert_eq!(view.text(), "alpha 🦀!\nbeta 世\ngamma 🚀!");
        assert_eq!(view.primary_position(), Position::new(0, 9));
        assert_eq!(
            view.cursor_state.selections,
            vec![
                Selection::cursor(Position::new(0, 9)),
                Selection::cursor(Position::new(2, 9)),
            ]
        );

        assert!(view.undo());
        assert_eq!(view.text(), "alpha 🦀\nbeta 世\ngamma 🚀");
        assert_eq!(view.primary_position(), Position::new(0, 8));
        assert_eq!(
            view.cursor_state.selections,
            vec![
                Selection::cursor(Position::new(0, 8)),
                Selection::cursor(Position::new(2, 8)),
            ]
        );

        assert!(view.redo());
        assert_eq!(view.text(), "alpha 🦀!\nbeta 世\ngamma 🚀!");
        assert_eq!(view.primary_position(), Position::new(0, 9));
        assert_eq!(
            view.cursor_state.selections,
            vec![
                Selection::cursor(Position::new(0, 9)),
                Selection::cursor(Position::new(2, 9)),
            ]
        );

        // External push onto undo_stack falls back cleanly to offset_to_position without corrupting earlier snapshots
        {
            let mut buf = view.buffer.write();
            buf.insert(0, "// ");
            view.undo_stack.push_edit(TextEdit::insert(0, "// "));
        }
        assert!(view.undo());
        assert_eq!(view.text(), "alpha 🦀!\nbeta 世\ngamma 🚀!");
        assert_eq!(view.primary_position(), Position::new(0, 0));

        // Next undo still recovers the multi-cursor snapshot from before insert_text("!")
        assert!(view.undo());
        assert_eq!(view.text(), "alpha 🦀\nbeta 世\ngamma 🚀");
        assert_eq!(
            view.cursor_state.selections,
            vec![
                Selection::cursor(Position::new(0, 8)),
                Selection::cursor(Position::new(2, 8)),
            ]
        );
    }

    #[test]
    fn test_editor_view_regression_fold_clamp_utf16_surrogate_and_multicursor_newline_fold_shift() {
        use crate::folding::{FoldingRange, FoldingRangeKind};

        // probe_4: folding onto a header containing '🦀' clamps anchor & active without landing mid-surrogate
        let mut view = EditorView::from_str("// 🦀 header {\n    let x = 1;\n}");
        view.folding_model
            .add_range(FoldingRange::new(0, 2, FoldingRangeKind::Brace));
        view.cursor_state.selections = vec![Selection::new(
            Position::new(1, 4),
            Position::new(2, 0),
        )];
        // Line 0: "// " (3) + '🦀' (2 -> cols 3..5) + " header {"
        // Col 4 is mid-surrogate of '🦀', so clamp_utf16_col must land on 3, never 4!
        assert!(view.fold_at_cursor());
        assert_eq!(view.cursor_state.primary().anchor, Position::new(0, 3));
        assert_eq!(view.cursor_state.primary().active, Position::new(0, 0));

        // probe_5: multi-cursor newline insertion across a collapsed fold shifts it accurately
        let src = "fn f1() {\n    a\n}\nmid\nfn f2() {\n    b\n}\nend";
        let mut fold_view = EditorView::from_str(src);
        let registry = GrammarRegistry::default();
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        fold_view.set_language("rust", theme_svc, &registry);
        assert!(fold_view.folding_model.fold(0));
        assert!(fold_view.folding_model.fold(4));

        fold_view.set_primary_position(Position::new(3, 0));
        fold_view
            .cursor_state
            .add_selection(Selection::cursor(Position::new(7, 0)));
        fold_view.insert_text("\n");
        assert!(fold_view.folding_model.is_collapsed(0));
        assert!(fold_view.folding_model.is_collapsed(5));
        assert_eq!(fold_view.folding_model.collapsed.len(), 2);
    }

    #[test]
    fn test_editor_view_regression_duplicate_cursors_normalized_before_editing() {
        // probe_1d: duplicate empty cursors added via add_selection do not double-insert
        let mut view = EditorView::from_str("abcdef");
        view.set_primary_position(Position::new(0, 3));
        view.cursor_state
            .add_selection(Selection::cursor(Position::new(0, 3)));
        view.insert_text("X");
        assert_eq!(view.text(), "abcXdef");
        assert_eq!(
            view.cursor_state.selections,
            vec![Selection::cursor(Position::new(0, 4))]
        );

        // probe_1e: duplicate empty cursors do not drift on delete_backwards or delete_forwards
        let mut del_view = EditorView::from_str("abcdef");
        del_view.set_primary_position(Position::new(0, 4));
        del_view
            .cursor_state
            .add_selection(Selection::cursor(Position::new(0, 4)));
        del_view.delete_backwards();
        assert_eq!(del_view.text(), "abcef");
        assert_eq!(
            del_view.cursor_state.selections,
            vec![Selection::cursor(Position::new(0, 3))]
        );

        del_view
            .cursor_state
            .add_selection(Selection::cursor(Position::new(0, 3)));
        del_view.delete_forwards();
        assert_eq!(del_view.text(), "abcf");
        assert_eq!(
            del_view.cursor_state.selections,
            vec![Selection::cursor(Position::new(0, 3))]
        );
    }

    #[test]
    fn test_editor_view_regression_stale_scroll_top_after_fold_and_word_wrap_off() {
        // 1. Fold contraction clamps scroll_top & keeps MouseMove diagnostic hover, MouseDown, and ScrollWheel accurate
        let mut lines = vec!["fn outer() {".to_string()];
        for i in 1..=20 {
            lines.push(format!("    let x{} = {};", i, i));
        }
        lines.push("}".to_string());
        lines.push("let err = 1;".to_string());
        let src = lines.join("\n");

        let mut view = EditorView::from_str(&src).with_minimap(false);
        let registry = GrammarRegistry::default();
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);
        view.set_diagnostics(vec![EditorDiagnostic::new(
            Range::new(Position::new(22, 0), Position::new(22, 12)),
            DiagnosticSeverity::Error,
            "Tail error",
        )]);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let gutter_w = view.gutter_width(&font);

        view.scroll_top = 18.0;
        view.set_primary_position(Position::new(5, 4));
        assert!(view.fold_at_cursor());
        // Visible lines now: line 0, line 22 -> max_scroll_top = 1.0
        assert_eq!(view.scroll_top, 1.0);

        // Render shows line 22 at row 1 (or row 0 if scroll_top == 1.0)
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("let err = 1;"));

        // Even if scroll_top becomes stale externally before an event, MouseMove clamps & triggers hover
        view.scroll_top = 18.0;
        let hover_ev = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: Point::new(bounds.min_x() + gutter_w + 16.0, bounds.min_y() + font.line_height * 0.5),
        });
        assert_eq!(view.handle_event(&hover_ev, bounds), EventResult::Consumed);
        assert!(view.hovered_diagnostic.is_some());
        assert_eq!(view.scroll_top, 1.0);

        // MouseDown with stale scroll_top clamps and lands on visibly rendered line 22
        view.scroll_top = 18.0;
        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(bounds.min_x() + gutter_w + 16.0, bounds.min_y() + font.line_height * 0.5),
            rustcode_platform::render::MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click_ev, bounds), EventResult::Consumed);
        assert_eq!(view.primary_position().line, 22);
        assert_eq!(view.scroll_top, 1.0);

        // ScrollWheel up from stale scroll_top moves immediately instead of remaining pinned at max
        view.scroll_top = 18.0;
        let scroll_up = InputEvent::ScrollWheel(rustcode_platform::render::ScrollEvent {
            position: Point::new(100.0, 100.0),
            delta_x: 0.0,
            delta_y: font.line_height,
            modifiers: Modifiers::none(),
        });
        assert_eq!(view.handle_event(&scroll_up, bounds), EventResult::Consumed);
        assert_eq!(view.scroll_top, 0.0);

        // 2. Switching wordWrap from WordWrapColumn to Off clamps scroll_top and keeps MouseMove hover working
        let long_line = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike";
        let mut wrap_view = EditorView::from_str(&format!("{}\nlet tail_err = 1;", long_line))
            .with_minimap(false)
            .with_word_wrap(WordWrapMode::WordWrapColumn)
            .with_word_wrap_column(10);
        wrap_view.set_diagnostics(vec![EditorDiagnostic::new(
            Range::new(Position::new(1, 0), Position::new(1, 12)),
            DiagnosticSeverity::Error,
            "Wrap tail error",
        )]);
        let mut wrap_scene = Scene::new();
        wrap_view.render(bounds, &theme, &font, &mut wrap_scene);
        wrap_view.scroll_top = 7.0;
        wrap_view.set_word_wrap(WordWrapMode::Off);
        assert_eq!(wrap_view.scroll_top, 1.0);
        let wrap_hover = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: Point::new(
                bounds.min_x() + wrap_view.gutter_width(&font) + 16.0,
                bounds.min_y() + font.line_height * 0.5,
            ),
        });
        assert_eq!(
            wrap_view.handle_event(&wrap_hover, bounds),
            EventResult::Consumed
        );
        assert!(wrap_view.hovered_diagnostic.is_some());
    }

    #[test]
    fn test_editor_view_regression_undo_redo_preserves_shifted_collapsed_fold() {
        let registry = GrammarRegistry::default();

        // 1. 3-function case: folding fn b(), inserting multiple lines in fn a(), undo & redo
        let src3 = "fn a() {\n    x\n}\nfn b() {\n    y\n}\nfn c() {\n    z\n}";
        let mut view = EditorView::from_str(src3);
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);
        assert!(view.folding_model.fold(3));
        assert_eq!(view.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![3]);

        view.set_primary_position(Position::new(1, 5));
        view.insert_text("\n    a\n    b\n    c");
        assert_eq!(view.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![6]);

        // Set scroll_top to the bottom of the expanded buffer to verify undo clamps scroll_top
        view.scroll_top = 8.0;
        assert!(view.undo());
        assert_eq!(view.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![3]);
        assert!(view.scroll_top <= 6.0);

        assert!(view.redo());
        assert_eq!(view.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![6]);

        // 2. 2-function case without fn c(): fn b() must stay collapsed at line 3 on undo (never silently unfolded)
        let src2 = "fn a() {\n    x\n}\nfn b() {\n    y\n}";
        let mut view2 = EditorView::from_str(src2);
        let theme_svc2 = rustcode_platform::theme::ThemeService::default_dark_theme();
        view2.set_language("rust", theme_svc2, &registry);
        assert!(view2.folding_model.fold(3));
        view2.set_primary_position(Position::new(1, 5));
        view2.insert_text("\n    a\n    b\n    c");
        assert_eq!(view2.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![6]);
        assert!(view2.undo());
        assert_eq!(view2.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![3]);
        assert!(view2.redo());
        assert_eq!(view2.folding_model.collapsed.iter().copied().collect::<Vec<_>>(), vec![6]);

        // 3. Multi-cursor newline edits above & between two collapsed folds
        let src_mc = "fn a() {\n    x\n}\nfn b() {\n    y\n}\nlet mid = 1;\nfn c() {\n    z\n}";
        let mut view_mc = EditorView::from_str(src_mc);
        let theme_svc_mc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view_mc.set_language("rust", theme_svc_mc, &registry);
        assert!(view_mc.folding_model.fold(3));
        assert!(view_mc.folding_model.fold(7));
        view_mc.set_primary_position(Position::new(1, 5));
        view_mc
            .cursor_state
            .add_selection(Selection::cursor(Position::new(6, 12)));
        view_mc.insert_text("\n");
        assert_eq!(
            view_mc.folding_model.collapsed.iter().copied().collect::<Vec<_>>(),
            vec![4, 9]
        );
        assert!(view_mc.undo());
        assert_eq!(
            view_mc.folding_model.collapsed.iter().copied().collect::<Vec<_>>(),
            vec![3, 7]
        );
        assert!(view_mc.redo());
        assert_eq!(
            view_mc.folding_model.collapsed.iter().copied().collect::<Vec<_>>(),
            vec![4, 9]
        );
    }

    #[test]
    fn test_editor_view_regression_external_push_edit_after_undo_no_stale_redo_snapshot() {
        let mut view = EditorView::from_str("hello\nworld");

        // Edit 1: single cursor insert "A" at (0, 0)
        view.set_primary_position(Position::new(0, 0));
        view.insert_text("A");
        assert_eq!(view.text(), "Ahello\nworld");

        // Edit 2: multi-cursor insert "!!" on lines 0 and 1
        view.set_primary_position(Position::new(0, 6));
        view.cursor_state
            .add_selection(Selection::cursor(Position::new(1, 5)));
        view.insert_text("!!");
        assert_eq!(view.text(), "Ahello!!\nworld!!");
        assert_eq!(view.cursor_state.selections.len(), 2);

        // Undo Edit 2 -> puts Edit 2 snapshot on cursor_redo_snapshots
        assert!(view.undo());
        assert_eq!(view.text(), "Ahello\nworld");

        // External push_edit clears undo_stack.future; stale redo snapshot must NOT leak onto this edit
        {
            let mut buf = view.buffer.write();
            buf.insert(0, "EXT_");
            view.undo_stack.push_edit(TextEdit::insert(0, "EXT_"));
        }
        assert_eq!(view.text(), "EXT_Ahello\nworld");

        assert!(view.undo());
        assert_eq!(view.text(), "Ahello\nworld");
        assert_eq!(view.cursor_state.selections.len(), 1);

        assert!(view.redo());
        assert_eq!(view.text(), "EXT_Ahello\nworld");
        assert_eq!(
            view.cursor_state.selections.len(),
            1,
            "Stale redo snapshot from discarded Edit 2 leaked onto external Edit 3"
        );
        assert_eq!(view.primary_position(), Position::new(0, 4));
    }

    #[test]
    fn test_editor_view_regression_undo_redo_unfolds_anchor_and_active_lines() {
        let registry = GrammarRegistry::default();
        let src = "fn a() {\n    x\n}\nfn b() {\n    y\n}";
        let mut view = EditorView::from_str(src);
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);

        // Multi-line selection with anchor inside fn a() (line 1) and active inside fn b() (line 4)
        view.cursor_state.selections = vec![Selection::new(
            Position::new(1, 4),
            Position::new(4, 5),
        )];
        assert!(view.apply_text_edits(&[RangeEdit::new(
            Range::new(Position::new(4, 5), Position::new(4, 5)),
            "_edited",
        )]));
        assert_eq!(view.text(), "fn a() {\n    x\n}\nfn b() {\n    y_edited\n}");

        // Collapse fn a() (0..=2) before undoing
        assert!(view.folding_model.fold(0));
        assert!(view.folding_model.is_line_hidden(1));

        // Undo restores pre_sels with anchor at line 1 and must unfold fn a() so anchor is visible
        assert!(view.undo());
        assert_eq!(view.text(), src);
        assert_eq!(
            view.cursor_state.primary(),
            &Selection::new(Position::new(1, 4), Position::new(4, 5))
        );
        assert!(
            !view.folding_model.is_line_hidden(1),
            "Selection anchor line 1 remained hidden after undo"
        );
        assert!(!view.folding_model.is_collapsed(0));
        assert!(!view.folding_model.is_line_hidden(4));

        // Collapse fn b() (3..=5) and redo: active line 4 must also be unfolded
        assert!(view.folding_model.fold(3));
        assert!(view.folding_model.is_line_hidden(4));
        assert!(view.redo());
        assert!(!view.folding_model.is_line_hidden(4));
        assert!(!view.folding_model.is_collapsed(3));
    }

    #[test]
    fn test_editor_view_regression_non_default_font_metrics_hittest_gutter_and_hover() {
        let registry = GrammarRegistry::default();
        let src = "fn alpha() {\n    let a = 1;\n    let b = a + 2;\n    let diagnostic_here = b;\n}\n";
        let mut view = EditorView::from_str(src);
        let theme_svc = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_svc, &registry);
        view.set_diagnostics(vec![EditorDiagnostic {
            range: Range::new(Position::new(3, 8), Position::new(3, 23)),
            severity: DiagnosticSeverity::Error,
            message: "bad variable".to_string(),
            source: Some("rustc".to_string()),
            code: Some("E0425".to_string()),
        }]);

        // Non-default 24px font: line_height=36.0, char_width=14.0, gutter_w=84.0
        let font = FontMetrics::new("monospace", 24.0);
        assert!((font.line_height - 36.0).abs() < f32::EPSILON);
        assert!((font.char_width - 14.0).abs() < f32::EPSILON);
        let gutter_w = view.gutter_width(&font);
        assert!((gutter_w - 84.0).abs() < f32::EPSILON);

        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(40.0, 20.0, 700.0, 400.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // 1. MouseDown text hit-test on line 3, col 8
        let click_pos = Point::new(
            bounds.min_x() + gutter_w + 8.0 + 8.0 * font.char_width,
            bounds.min_y() + 3.5 * font.line_height,
        );
        let click_ev = InputEvent::MouseDown(MouseEvent {
            position: click_pos,
            button: rustcode_platform::render::MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(view.handle_event(&click_ev, bounds), EventResult::Consumed);
        assert_eq!(view.primary_position(), Position::new(3, 8));
        let release_ev = InputEvent::MouseUp(MouseEvent {
            position: click_pos,
            button: rustcode_platform::render::MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(view.handle_event(&release_ev, bounds), EventResult::Consumed);

        // 2. MouseMove diagnostic hover on line 3, col 15
        let hover_pos = Point::new(
            bounds.min_x() + gutter_w + 8.0 + 15.0 * font.char_width,
            bounds.min_y() + 3.5 * font.line_height,
        );
        let hover_ev = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: hover_pos,
        });
        assert_eq!(view.handle_event(&hover_ev, bounds), EventResult::Consumed);
        assert!(view.hovered_diagnostic.is_some());

        // 3. MouseDown on fold chevron on line 0 (min_x + gutter_w - 8.0)
        let chevron_ev = InputEvent::MouseDown(MouseEvent {
            position: Point::new(
                bounds.min_x() + gutter_w - 8.0,
                bounds.min_y() + 0.5 * font.line_height,
            ),
            button: rustcode_platform::render::MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(view.handle_event(&chevron_ev, bounds), EventResult::Consumed);
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::FoldToggled {
                line: 0,
                collapsed: true,
            })
        );
        assert!(view.folding_model.is_collapsed(0));
        assert!(view.breakpoints.is_empty());

        // Unfold and verify left-gutter breakpoint click still works
        assert!(view.folding_model.unfold(0));
        let bp_ev = InputEvent::MouseDown(MouseEvent {
            position: Point::new(bounds.min_x() + 10.0, bounds.min_y() + 0.5 * font.line_height),
            button: rustcode_platform::render::MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(view.handle_event(&bp_ev, bounds), EventResult::Consumed);
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::BreakpointToggled {
                line: 1,
                added: true,
            })
        );

        // 4. ScrollWheel uses rendered font.line_height (36.0)
        let scroll_ev = InputEvent::ScrollWheel(rustcode_platform::render::ScrollEvent {
            position: click_pos,
            delta_x: 0.0,
            delta_y: -36.0,
            modifiers: Modifiers::default(),
        });
        assert_eq!(view.handle_event(&scroll_ev, bounds), EventResult::Consumed);
        assert!((view.scroll_top - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_editor_view_regression_unrendered_scroll_wheel_undo_clamps_all_wrap_modes() {
        let bounds = Rect::from_xywh(0.0, 0.0, 500.0, 300.0);
        for mode in [
            WordWrapMode::Off,
            WordWrapMode::On,
            WordWrapMode::WordWrapColumn,
            WordWrapMode::Bounded,
        ] {
            let mut view = EditorView::from_str("initial")
                .with_word_wrap(mode)
                .with_word_wrap_column(20);
            view.set_primary_position(Position::new(0, 7));

            let mut many_lines = String::new();
            for i in 1..=25 {
                many_lines.push_str(&format!("\nline {}", i));
            }
            view.insert_text(&many_lines);
            assert_eq!(view.buffer.read().line_count(), 26);

            // Dispatch ScrollWheel without any prior render()
            let scroll_ev = InputEvent::ScrollWheel(rustcode_platform::render::ScrollEvent {
                position: Point::new(100.0, 100.0),
                delta_x: 0.0,
                delta_y: -500.0,
                modifiers: Modifiers::default(),
            });
            assert_eq!(view.handle_event(&scroll_ev, bounds), EventResult::Consumed);
            assert!(
                view.scroll_top > 5.0,
                "mode={:?} should have scrolled down before undo",
                mode
            );

            // Undo contracts back to 1 line ("initial"); scroll_top must clamp to 0.0
            assert!(view.undo());
            assert_eq!(view.buffer.read().line_count(), 1);
            assert_eq!(
                view.scroll_top, 0.0,
                "mode={:?} left stale scroll_top={} after undo without prior render",
                mode, view.scroll_top
            );
        }

        // Also verify KeyDown with zero-sized Rect::default() does NOT seed last_render_bounds,
        // while WordWrapColumn and 1-char On/Bounded still clamp safely when never rendered.
        let mut col_view = EditorView::from_str("123456789012345678901234567890")
            .with_word_wrap(WordWrapMode::WordWrapColumn)
            .with_word_wrap_column(20);
        let key_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent {
            key: KeyCode::ArrowRight,
            modifiers: Modifiers::default(),
            text: None,
        });
        assert_eq!(
            col_view.handle_event(&key_ev, Rect::default()),
            EventResult::Consumed
        );
        assert!(col_view.last_render_bounds.lock().is_none());
        col_view.scroll_top = 10.0;
        col_view.set_word_wrap_column(40);
        assert_eq!(col_view.scroll_top, 0.0);

        for mode in [WordWrapMode::On, WordWrapMode::Bounded] {
            let mut unrendered = EditorView::from_str("a")
                .with_word_wrap(mode)
                .with_word_wrap_column(20);
            unrendered.set_primary_position(Position::new(0, 1));
            unrendered.insert_text("\nb\nc\nd\ne");
            unrendered.scroll_top = 4.0;
            assert!(unrendered.undo());
            assert!(unrendered.last_render_bounds.lock().is_none());
            assert_eq!(unrendered.scroll_top, 0.0);
        }
    }

    #[test]
    fn test_editor_view_find_replace_single_undo_utf16_crlf_and_fold_unfold() {
        // 1. Replace All is a single atomic undo entry and preserves UTF-16 + CRLF
        let original = "🚀 café\r\nhello café\r\n";
        let doc = Arc::new(RwLock::new(TextDocument::new(original, None, Some("plaintext"))));
        let mut view = EditorView::new(doc.read().buffer.clone()).with_document(doc.clone());

        view.open_replace();
        view.find_replace.query = "café".to_string();
        view.recompute_find_matches(true);
        assert_eq!(view.find_replace.matches.len(), 2);
        assert_eq!(view.find_replace.status_text(), "1 of 2");
        assert_eq!(view.find_replace.matches[0].range.start, Position::new(0, 3));
        assert_eq!(view.find_replace.matches[0].range.end, Position::new(0, 7));

        view.find_replace.replacement = "espresso".to_string();
        let replaced = view.replace_all();
        assert_eq!(replaced, 2);
        assert_eq!(view.text(), "🚀 espresso\r\nhello espresso\r\n");
        assert!(view.is_dirty());

        // Single undo reverts both replacements atomically
        assert!(view.undo());
        assert_eq!(view.text(), original);

        // Single redo reapplies both replacements atomically
        assert!(view.redo());
        assert_eq!(view.text(), "🚀 espresso\r\nhello espresso\r\n");

        // 2. Selection-seeded open_find & collapsed fold auto-unfold
        let mut fold_view = EditorView::from_str("fn outer() {\n    let hidden = 1;\n}\n");
        fold_view.set_primary_position(Position::new(0, 0));
        assert!(fold_view.fold_at_cursor());
        assert!(fold_view.folding_model.is_collapsed(0));

        fold_view.open_find();
        fold_view.find_replace.query = "hidden".to_string();
        fold_view.recompute_find_matches(true);
        assert!(!fold_view.folding_model.is_collapsed(0));
        assert_eq!(fold_view.primary_position().line, 1);

        // 3. Invalid regex does not panic or mutate buffer
        let before = fold_view.text();
        fold_view.open_replace();
        fold_view.find_replace.is_regex = true;
        fold_view.find_replace.query = "[unclosed".to_string();
        fold_view.recompute_find_matches(true);
        assert!(fold_view.find_replace.error.is_some());
        assert_eq!(fold_view.replace_all(), 0);
        assert_eq!(fold_view.text(), before);

        // 4. Selection-seeded Ctrl+F
        let mut sel_view = EditorView::from_str("word one\nword two\n");
        *sel_view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(0, 4));
        sel_view.open_find();
        assert_eq!(sel_view.find_replace.query, "word");
        assert_eq!(sel_view.find_replace.status_text(), "1 of 2");
        assert!(sel_view.find_next());
        assert_eq!(sel_view.find_replace.status_text(), "2 of 2");
        assert!(sel_view.find_next());
        assert_eq!(sel_view.find_replace.status_text(), "1 of 2");
        assert!(sel_view.find_prev());
        assert_eq!(sel_view.find_replace.status_text(), "2 of 2");
    }

    #[test]
    fn test_editor_view_find_replace_tier5_zero_width_regex_and_emoji_crlf() {
        // Zero-width regex Replace All on emoji + CRLF terminates cleanly and never corrupts \r\n
        let mut view = EditorView::from_str("😀\r\na😀b\r\n");
        view.open_replace();
        view.find_replace.is_regex = true;
        view.find_replace.query = "^".to_string();
        view.find_replace.replacement = "> ".to_string();
        view.recompute_find_matches(false);
        let replaced = view.replace_all();
        assert_eq!(replaced, 3);
        assert_eq!(view.text(), "> 😀\r\n> a😀b\r\n> ");
        assert!(view.undo());
        assert_eq!(view.text(), "😀\r\na😀b\r\n");

        // Lookaround and malformed regexes fail safely without mutating buffer
        for pat in ["(?=a)", "(?invalid"] {
            view.find_replace.query = pat.to_string();
            view.recompute_find_matches(false);
            assert!(view.find_replace.error.is_some());
            assert_eq!(view.replace_all(), 0);
            assert_eq!(view.text(), "😀\r\na😀b\r\n");
        }
    }

    #[test]
    fn test_editor_view_replace_current_zero_width_empty_replacement_advances() {
        let mut view = EditorView::from_str("😀\r\nfoo\r\n");
        view.open_replace();
        view.find_replace.is_regex = true;
        view.find_replace.query = "^".to_string();
        view.find_replace.replacement = String::new();
        view.recompute_find_matches(true);

        assert_eq!(view.find_replace.matches.len(), 3);
        assert_eq!(view.find_replace.current_match, Some(0));

        // Each replace_current() advances cleanly without pushing no-op undo entries
        assert!(view.replace_current());
        assert_eq!(view.find_replace.current_match, Some(1));
        assert!(!view.undo_stack.can_undo());

        assert!(view.replace_current());
        assert_eq!(view.find_replace.current_match, Some(2));
        assert!(!view.undo_stack.can_undo());

        // Advancing from EOF match wraps back to match 0
        assert!(view.replace_current());
        assert_eq!(view.find_replace.current_match, Some(0));
        assert_eq!(view.text(), "😀\r\nfoo\r\n");
        assert!(!view.undo_stack.can_undo());

        // Also check CRLF-only lines ("\r\n\r\n") advance cleanly past 2-byte CRLF
        let mut crlf_view = EditorView::from_str("\r\n\r\n");
        crlf_view.open_replace();
        crlf_view.find_replace.is_regex = true;
        crlf_view.find_replace.query = "^".to_string();
        crlf_view.find_replace.replacement = String::new();
        crlf_view.recompute_find_matches(true);
        assert_eq!(crlf_view.find_replace.current_match, Some(0));
        assert!(crlf_view.replace_current());
        assert_eq!(crlf_view.find_replace.current_match, Some(1));
        assert!(!crlf_view.undo_stack.can_undo());
    }

    #[test]
    fn test_editor_view_replace_current_zero_width_non_empty_converges_and_replace_all_noop() {
        let cases: &[(&str, &str, &str, usize, &str)] = &[
            ("😀\r\nfoo\r\n", "$", "X", 3, "😀X\r\nfooX\r\nX"),
            ("😀\r\nfoo\r\n", "a*", "X", 7, "X😀X\r\nXfXoXoX\r\nX"),
            ("😀\r\nfoo\r\n", ".*", "X", 5, "XX\r\nXX\r\nX"),
            ("\r\n\r\n", "$", "X", 3, "X\r\nX\r\nX"),
            ("\r\n\r\n", ".*", "X", 3, "X\r\nX\r\nX"),
            ("aaab", "a*", "X", 3, "XXbX"),
            ("😀\r\nfoo\r\n", "^", "X\n", 3, "X\n😀\r\nX\nfoo\r\nX\n"),
            ("", ".*", "X", 1, "X"),
        ];

        for &(initial, query, rep, expected_steps, expected_text) in cases {
            let mut view = EditorView::from_str(initial);
            view.open_replace();
            view.find_replace.is_regex = true;
            view.find_replace.query = query.to_string();
            view.find_replace.replacement = rep.to_string();
            view.recompute_find_matches(true);
            assert_eq!(
                view.find_replace.matches.len(),
                expected_steps,
                "initial={initial:?} query={query:?}"
            );

            for step in 0..expected_steps {
                assert!(
                    view.replace_current(),
                    "step {step} failed for initial={initial:?} query={query:?}"
                );
            }
            assert_eq!(
                view.text(),
                expected_text,
                "diverged for initial={initial:?} query={query:?} rep={rep:?}"
            );
            assert_eq!(
                view.find_replace.current_match,
                Some(0),
                "did not wrap to Some(0) for initial={initial:?} query={query:?}"
            );

            // Verify N replace_current steps converge identically to replace_all
            let mut all_view = EditorView::from_str(initial);
            all_view.open_replace();
            all_view.find_replace.is_regex = true;
            all_view.find_replace.query = query.to_string();
            all_view.find_replace.replacement = rep.to_string();
            all_view.recompute_find_matches(false);
            assert_eq!(all_view.replace_all(), expected_steps);
            assert_eq!(all_view.text(), expected_text);

            // Undo step-by-step restores initial text
            for _ in 0..expected_steps {
                assert!(view.undo());
            }
            assert_eq!(view.text(), initial);
            assert!(!view.undo_stack.can_undo());
        }

        // replace_all() on zero-width regex with empty replacement is a true no-op
        let doc = Arc::new(RwLock::new(TextDocument::new(
            "😀\r\nfoo\r\n",
            None,
            Some("plaintext"),
        )));
        let mut noop_view =
            EditorView::new(doc.read().buffer.clone()).with_document(doc.clone());
        noop_view.open_replace();
        noop_view.find_replace.is_regex = true;
        noop_view.find_replace.query = "^".to_string();
        noop_view.find_replace.replacement = String::new();
        noop_view.recompute_find_matches(false);
        assert_eq!(noop_view.replace_all(), 0);
        assert!(!noop_view.undo_stack.can_undo());
        assert!(!noop_view.is_dirty());
        assert_eq!(noop_view.text(), "😀\r\nfoo\r\n");

        // Mixed zero-width + non-zero-width with empty replacement applies only the real edit
        let mut mixed_view = EditorView::from_str("aaab");
        mixed_view.open_replace();
        mixed_view.find_replace.is_regex = true;
        mixed_view.find_replace.query = "a*".to_string();
        mixed_view.find_replace.replacement = String::new();
        mixed_view.recompute_find_matches(false);
        assert_eq!(mixed_view.replace_all(), 3);
        assert_eq!(mixed_view.text(), "b");
        assert!(mixed_view.undo_stack.can_undo());
        assert!(mixed_view.undo());
        assert_eq!(mixed_view.text(), "aaab");
    }

    #[test]
    fn test_editor_view_clipboard_and_empty_selection_line_ops_m3_01() {
        let external_clip = Arc::new(Mutex::new(String::new()));
        let r_clip = external_clip.clone();
        let w_clip = external_clip.clone();
        let mut view = EditorView::from_str("alpha\nbeta\ngamma\n").with_clipboard_callbacks(
            Arc::new(move || Some(r_clip.lock().clone())),
            Arc::new(move |s| *w_clip.lock() = s.to_string()),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // 1. Standard selection Copy + Paste
        *view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(0, 5));
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('c'),
                Modifiers { ctrl: true, shift: false, alt: false, meta: false },
            )),
            bounds,
        );
        assert_eq!(*external_clip.lock(), "alpha");

        view.cursor_state.set_primary(Position::new(2, 5));
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('v'),
                Modifiers { ctrl: true, shift: false, alt: false, meta: false },
            )),
            bounds,
        );
        assert_eq!(view.text(), "alpha\nbeta\ngammaalpha\n");
        assert!(view.undo());
        assert_eq!(view.text(), "alpha\nbeta\ngamma\n");

        // 2. Empty-selection line copy + paste above current line (VS Code style)
        view.cursor_state.set_primary(Position::new(1, 2));
        view.copy();
        assert_eq!(*external_clip.lock(), "beta\n");
        view.cursor_state.set_primary(Position::new(0, 3));
        view.paste();
        assert_eq!(view.text(), "beta\nalpha\nbeta\ngamma\n");
        assert!(view.undo());
        assert_eq!(view.text(), "alpha\nbeta\ngamma\n");

        // 3. Empty-selection line cut removes whole line + atomic undo
        view.cursor_state.set_primary(Position::new(1, 1));
        view.cut();
        assert_eq!(*external_clip.lock(), "beta\n");
        assert_eq!(view.text(), "alpha\ngamma\n");
        assert!(view.undo());
        assert_eq!(view.text(), "alpha\nbeta\ngamma\n");
    }

    #[test]
    fn test_editor_view_mouse_drag_and_multi_click_m3_02() {
        use rustcode_platform::render::MouseMoveEvent;
        let mut view = EditorView::from_str("hello_world second\nthird line\n");
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let gutter_w = view.gutter_width(&font);
        let text_x = bounds.min_x() + gutter_w + 8.0;

        // 1. Forward mouse drag selection across columns 0..5 ("hello")
        let p_start = Point::new(text_x, bounds.min_y() + 4.0);
        let p_end = Point::new(text_x + 5.0 * font.char_width, bounds.min_y() + 4.0);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p_start, MouseButton::Left)),
            bounds,
        );
        view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: p_end }), bounds);
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(p_end, MouseButton::Left)), bounds);
        let sel = view.cursor_state.primary();
        assert_eq!(sel.start(), Position::new(0, 0));
        assert_eq!(sel.end(), Position::new(0, 5));

        // 2. Backward mouse drag selection from col 11 to col 6
        let p_b1 = Point::new(text_x + 11.0 * font.char_width, bounds.min_y() + 4.0);
        let p_b2 = Point::new(text_x + 6.0 * font.char_width, bounds.min_y() + 4.0);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p_b1, MouseButton::Left)),
            bounds,
        );
        view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: p_b2 }), bounds);
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(p_b2, MouseButton::Left)), bounds);
        let sel_back = view.cursor_state.primary();
        assert_eq!(sel_back.start(), Position::new(0, 6));
        assert_eq!(sel_back.end(), Position::new(0, 11));

        // 3. Double-click selects whole identifier "hello_world"
        let p_word = Point::new(text_x + 3.0 * font.char_width, bounds.min_y() + 4.0);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p_word, MouseButton::Left).with_click_count(2)),
            bounds,
        );
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(p_word, MouseButton::Left)), bounds);
        let wsel = view.cursor_state.primary();
        assert_eq!(wsel.start(), Position::new(0, 0));
        assert_eq!(wsel.end(), Position::new(0, 11));

        // 4. Triple-click selects entire line including newline (0,0)..(1,0)
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p_word, MouseButton::Left).with_click_count(3)),
            bounds,
        );
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(p_word, MouseButton::Left)), bounds);
        let lsel = view.cursor_state.primary();
        assert_eq!(lsel.start(), Position::new(0, 0));
        assert_eq!(lsel.end(), Position::new(1, 0));
    }

    #[test]
    fn test_editor_view_scrollbar_and_minimap_drag_m3_03() {
        use rustcode_platform::render::MouseMoveEvent;
        let mut long_text = String::new();
        for i in 0..200 {
            long_text.push_str(&format!(
                "line_{i:03}_with_plenty_of_horizontal_content_to_exceed_viewport_width_easily_1234567890\n"
            ));
        }
        let mut view = EditorView::from_str(&long_text);
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 500.0, 300.0);
        let gutter_w = view.gutter_width(&font);

        // Vertical scrollbar drag moves scroll_top into [0, max_scroll]
        let vtrack = view.vertical_scrollbar_rect(bounds, gutter_w).unwrap();
        let v_start = Point::new(vtrack.min_x() + 4.0, vtrack.min_y() + 10.0);
        let v_end = Point::new(vtrack.min_x() + 4.0, vtrack.max_y() - 10.0);
        assert_eq!(
            view.handle_event(&InputEvent::MouseDown(MouseEvent::new(v_start, MouseButton::Left)), bounds),
            EventResult::Consumed
        );
        assert_eq!(
            view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: v_end }), bounds),
            EventResult::Consumed
        );
        assert!(view.scroll_top > 50.0);
        assert!(view.scroll_top <= 200.0);
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(v_end, MouseButton::Left)), bounds);

        // Horizontal scrollbar drag moves scroll_left cleanly
        let htrack = view.horizontal_scrollbar_rect(bounds, gutter_w, &font).unwrap();
        let h_start = Point::new(htrack.min_x() + 8.0, htrack.min_y() + 4.0);
        let h_end = Point::new(htrack.max_x() - 8.0, htrack.min_y() + 4.0);
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(h_start, MouseButton::Left)), bounds);
        view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: h_end }), bounds);
        assert!(view.scroll_left > 5.0);
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(h_end, MouseButton::Left)), bounds);

        // Minimap continuous drag updates scroll_top
        let mm_rect = view.minimap_rect_with_gutter(bounds, gutter_w).unwrap();
        let mm_top = Point::new(mm_rect.min_x() + 10.0, mm_rect.min_y() + 5.0);
        let mm_mid = Point::new(mm_rect.min_x() + 10.0, mm_rect.min_y() + mm_rect.height() * 0.5);
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(mm_top, MouseButton::Left)), bounds);
        assert!(view.minimap_dragging);
        view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: mm_mid }), bounds);
        assert!(view.scroll_top > 10.0);
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(mm_mid, MouseButton::Left)), bounds);
        assert!(!view.minimap_dragging);
    }

    #[test]
    fn test_editor_view_toggle_line_comments_across_grammars_m3_04() {
        let registry = GrammarRegistry::new();
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        let ctrl_slash = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('/'),
            Modifiers { ctrl: true, shift: false, alt: false, meta: false },
        ));
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // All 14 built-in languages respond cleanly to Ctrl+/
        for (lang, expected_prefix) in [
            ("rust", "// "),
            ("javascript", "// "),
            ("typescript", "// "),
            ("c", "// "),
            ("cpp", "// "),
            ("go", "// "),
            ("python", "# "),
            ("toml", "# "),
            ("yaml", "# "),
            ("shellscript", "# "),
            ("html", "<!-- "),
            ("css", "/* "),
            ("json", "// "),
            ("markdown", "<!-- "),
            ("plaintext", "// "),
        ] {
            let mut v = EditorView::from_str("hello\n");
            v.set_language(lang, theme.clone(), &registry);
            v.handle_event(&ctrl_slash, bounds);
            assert!(
                v.text().starts_with(expected_prefix),
                "lang={lang} expected prefix {expected_prefix:?}, got {:?}",
                v.text()
            );
            v.handle_event(&ctrl_slash, bounds);
            assert_eq!(v.text(), "hello\n", "uncomment failed for lang={lang}");
        }

        // Mixed selection comments ALL lines (uniform rule), preserves common indent, and undo restores
        let mut mixed = EditorView::from_str("    // line 1\n    line 2\n        line 3\n");
        mixed.set_language("rust", theme, &registry);
        *mixed.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(2, 10));
        mixed.handle_event(&ctrl_slash, bounds);
        assert_eq!(
            mixed.text(),
            "    // // line 1\n    // line 2\n    //     line 3\n"
        );
        // Second Ctrl+/ uncomments one level from every line
        mixed.handle_event(&ctrl_slash, bounds);
        assert_eq!(mixed.text(), "    // line 1\n    line 2\n        line 3\n");
        // Undo restores commented state cleanly
        assert!(mixed.undo());
        assert_eq!(
            mixed.text(),
            "    // // line 1\n    // line 2\n    //     line 3\n"
        );
    }

    #[test]
    fn test_editor_view_move_and_duplicate_lines_m3_05() {
        let mut view = EditorView::from_str("one\ntwo\nthree\nfour\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let alt_down = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowDown,
            Modifiers { ctrl: false, shift: false, alt: true, meta: false },
        ));
        let alt_up = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowUp,
            Modifiers { ctrl: false, shift: false, alt: true, meta: false },
        ));
        let shift_alt_down = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowDown,
            Modifiers { ctrl: false, shift: true, alt: true, meta: false },
        ));

        view.cursor_state.set_primary(Position::new(0, 2));
        view.handle_event(&alt_down, bounds);
        assert_eq!(view.text(), "two\none\nthree\nfour\n");
        assert_eq!(view.primary_position().line, 1);

        view.handle_event(&alt_up, bounds);
        assert_eq!(view.text(), "one\ntwo\nthree\nfour\n");
        assert_eq!(view.primary_position().line, 0);

        // Multi-line block duplicate down
        *view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 1), Position::new(1, 2));
        view.handle_event(&shift_alt_down, bounds);
        assert_eq!(view.text(), "one\ntwo\none\ntwo\nthree\nfour\n");
        assert!(view.undo());
        assert_eq!(view.text(), "one\ntwo\nthree\nfour\n");
    }

    #[test]
    fn test_editor_view_tab_indent_outdent_and_settings_m3_06() {
        let mut view = EditorView::from_str("alpha\nbeta\ngamma");
        view.set_tab_size(2);
        view.set_insert_spaces(true);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let tab = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Tab,
            Modifiers::none(),
        ));
        let shift_tab = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Tab,
            Modifiers { ctrl: false, shift: true, alt: false, meta: false },
        ));

        *view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 1), Position::new(2, 2));
        view.handle_event(&tab, bounds);
        assert_eq!(view.text(), "  alpha\n  beta\n  gamma");

        view.handle_event(&shift_tab, bounds);
        assert_eq!(view.text(), "alpha\nbeta\ngamma");

        // Tab-character mode (`insert_spaces = false`)
        view.set_tab_size(4);
        view.set_insert_spaces(false);
        *view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(1, 3));
        view.handle_event(&tab, bounds);
        assert_eq!(view.text(), "\talpha\n\tbeta\ngamma");
        view.handle_event(&shift_tab, bounds);
        assert_eq!(view.text(), "alpha\nbeta\ngamma");
    }

    #[test]
    fn test_editor_view_auto_close_brackets_and_matching_highlight_m3_07() {
        let mut view = EditorView::from_str("");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Auto-close '(' -> "()", cursor at (0, 1)
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('('),
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(view.text(), "()");
        assert_eq!(view.primary_position(), Position::new(0, 1));

        // Typing ')' overtypes the auto-closed ')' without duplicating
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char(')'),
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(view.text(), "()");
        assert_eq!(view.primary_position(), Position::new(0, 2));

        // Empty-pair Backspace deletes both '(' and ')' when inside "()"
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::ArrowLeft,
                Modifiers::none(),
            )),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Backspace,
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(view.text(), "");

        // Matching bracket highlight skips brackets inside strings & comments, handles Rust lifetimes
        let mut mview = EditorView::from_str("fn foo<'a>(s: &str) { let x = \"(\"; /* ) */ }");
        let registry = GrammarRegistry::new();
        mview.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &registry,
        );
        // Cursor at '(' in `(s: &str)` -> col 10, matches ')' at col 18
        mview.cursor_state.set_primary(Position::new(0, 10));
        assert_eq!(
            mview.matching_bracket_pair(),
            Some((Position::new(0, 10), Position::new(0, 18)))
        );
        // Cursor on '{' at col 20 -> matches '}' at col 43, skipping string "(" and comment ")"
        mview.cursor_state.set_primary(Position::new(0, 20));
        assert_eq!(
            mview.matching_bracket_pair(),
            Some((Position::new(0, 20), Position::new(0, 43)))
        );
        // Cursor inside string at "(" -> col 31: should return None
        mview.cursor_state.set_primary(Position::new(0, 31));
        assert_eq!(mview.matching_bracket_pair(), None);
    }

    #[test]
    fn test_editor_view_context_menu_m3_08() {
        let mut view = EditorView::from_str("let alpha = 1;\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Right-click opens context menu
        let rclick = InputEvent::MouseDown(MouseEvent::new(
            Point::new(120.0, 10.0),
            MouseButton::Right,
        ));
        assert_eq!(view.handle_event(&rclick, bounds), EventResult::Consumed);
        assert!(view.context_menu.is_visible);

        // Escape closes without mutating document
        let esc = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Escape,
            Modifiers::none(),
        ));
        assert_eq!(view.handle_event(&esc, bounds), EventResult::Consumed);
        assert!(!view.context_menu.is_visible);
        assert_eq!(view.text(), "let alpha = 1;\n");

        // Re-open near right/bottom edge and verify clamped bounds + item click dispatch
        let rclick_edge = InputEvent::MouseDown(MouseEvent::new(
            Point::new(790.0, 590.0),
            MouseButton::Right,
        ));
        view.handle_event(&rclick_edge, bounds);
        let menu_rect = view.context_menu.compute_bounds(bounds).unwrap();
        assert!(menu_rect.max_x() <= bounds.max_x());
        assert!(menu_rect.max_y() <= bounds.max_y());

        // Click "Go to Definition" (index 3)
        let go_def_pt = Point::new(
            menu_rect.min_x() + 20.0,
            menu_rect.min_y()
                + EditorContextMenu::PADDING_Y
                + 3.5 * EditorContextMenu::ITEM_HEIGHT,
        );
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(go_def_pt, MouseButton::Left)),
            bounds,
        );
        assert!(!view.context_menu.is_visible);
        assert!(matches!(view.take_last_action(), Some(EditorAction::GoToDefinition(_))));

        // Outside click dismisses cleanly
        view.handle_event(&rclick, bounds);
        assert!(view.context_menu.is_visible);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(600.0, 500.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(!view.context_menu.is_visible);
    }

    #[test]
    fn test_editor_view_grapheme_navigation_and_deletion_m3_09() {
        let initial = "e\u{0301}👨‍👩‍👧‍👦🇺🇸z";
        let mut view = EditorView::from_str(initial);

        // Move right through 4 grapheme clusters without landing mid-cluster
        view.move_cursor_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 2)); // after e\u{0301}
        view.move_cursor_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 13)); // after 👨‍👩‍👧‍👦 (11 UTF-16 code units)
        view.move_cursor_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 17)); // after 🇺🇸 (4 UTF-16 code units)
        view.move_cursor_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 18)); // after z

        // Move left back to before 🇺🇸 and delete forward (removes whole flag cluster)
        view.move_cursor_left(false);
        view.move_cursor_left(false);
        assert_eq!(view.primary_position(), Position::new(0, 13));
        view.delete_forwards();
        assert_eq!(view.text(), "e\u{0301}👨‍👩‍👧‍👦z");

        // Backspace removes entire ZWJ family emoji cluster cleanly
        view.delete_backwards();
        assert_eq!(view.text(), "e\u{0301}z");
        assert_eq!(view.primary_position(), Position::new(0, 2));

        // Backspace removes combining mark + base letter together
        view.delete_backwards();
        assert_eq!(view.text(), "z");
        assert_eq!(view.primary_position(), Position::new(0, 0));
    }

    #[test]
    fn test_editor_view_unicode_width_visual_cols_and_vertical_align_m3_10() {
        let mut view = EditorView::from_str("中文a\n012345\n");
        let font = FontMetrics::default_monospace();
        let theme_styles = WorkbenchThemeStyles::from_theme(
            &rustcode_platform::theme::ThemeService::default_dark_theme(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        // Place caret after "中文" (UTF-16 col = 2, display col = 4)
        view.cursor_state.set_primary(Position::new(0, 2));
        let mut scene = Scene::new();
        view.render(bounds, &theme_styles, &font, &mut scene);

        // Verify caret quad x matches display column 4, NOT char count 2
        let gutter_w = view.gutter_width(&font);
        let expected_caret_x = bounds.min_x() + gutter_w + 8.0 + 4.0 * font.char_width;
        let has_expected_caret = scene.quads().iter().any(|q| {
            (q.bounds.width() - 2.0).abs() < 0.1
                && (q.bounds.min_x() - expected_caret_x).abs() < 0.5
        });
        assert!(has_expected_caret, "caret should sit at display column 4");

        // Moving Down from after "中文" (display col 4) lands on '4' (col 4) on ASCII line
        view.move_cursor_down(false);
        assert_eq!(view.primary_position(), Position::new(1, 4));
        // Moving back Up returns to col 2 (after "中文")
        view.move_cursor_up(false);
        assert_eq!(view.primary_position(), Position::new(0, 2));
    }

    #[test]
    fn test_editor_view_lsp_hooks_hover_goto_completions_format() {
        let mut view = EditorView::from_str("fn foo() {}\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme_styles = WorkbenchThemeStyles::from_theme(
            &rustcode_platform::theme::ThemeService::default_dark_theme(),
        );

        // 1. LSP Hover card renders + mouse hover tracks cursor buffer pos
        view.set_lsp_hover(
            Some(LspHoverInfo {
                contents: "fn foo() -> ()".to_string(),
                range: None,
                position: Position::new(0, 3),
            }),
            Some(Point::new(100.0, 10.0)),
        );
        let mut scene = Scene::new();
        let before_runs = scene.glyph_runs().len();
        view.render(bounds, &theme_styles, &font, &mut scene);
        assert!(scene.glyph_runs().len() > before_runs);
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("fn foo()")));

        // 2. F12 & Ctrl+Click trigger GoToDefinition action
        view.cursor_state.set_primary(Position::new(0, 4));
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::F12,
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(
            view.take_last_action(),
            Some(EditorAction::GoToDefinition(Position::new(0, 4)))
        );

        let text_x = bounds.min_x() + view.gutter_width(&font) + 8.0;
        view.handle_event(
            &InputEvent::MouseDown(
                MouseEvent::new(Point::new(text_x + 3.0 * font.char_width, 4.0), MouseButton::Left)
                    .with_modifiers(Modifiers { ctrl: true, shift: false, alt: false, meta: false }),
            ),
            bounds,
        );
        assert!(matches!(
            view.take_last_action(),
            Some(EditorAction::GoToDefinition(p)) if p.line == 0
        ));

        // 3. Merge LSP completions alongside existing list
        view.autocomplete.show(
            vec![CompletionItem::new("println!").with_kind(CompletionItemKind::Function)],
            Position::new(0, 0),
            None,
        );
        view.merge_lsp_completions(
            vec![
                CompletionItem::new("foo").with_kind(CompletionItemKind::Function),
                CompletionItem::new("println!").with_kind(CompletionItemKind::Function),
            ],
            Position::new(0, 0),
            None,
        );
        assert_eq!(view.autocomplete.all_items.len(), 2);

        // 4. apply_format_edits delegates cleanly with undo
        view.apply_format_edits(&[RangeEdit {
            range: Range::new(Position::new(0, 0), Position::new(1, 0)),
            new_text: "fn foo() {\n}\n".to_string(),
        }]);
        assert_eq!(view.text(), "fn foo() {\n}\n");
        assert!(view.undo());
        assert_eq!(view.text(), "fn foo() {}\n");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_editor_view_treesitter_incremental_syntax_m3_16() {
        let mut view = EditorView::from_str("fn main() {\n\n    let val = 10;\n}\n");
        let registry = GrammarRegistry::new();
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme, &registry);

        // Open block comment on line 1 before `let val = 10;` on line 2 -> line 2 becomes comment via tree-sitter
        view.cursor_state.set_primary(Position::new(1, 0));
        view.insert_text("/* ");
        let line2 = view.buffer.read().get_line_content(2).unwrap();
        let mut hl = view.syntax_highlighter.lock();
        let tokens_comment = hl.as_mut().unwrap().get_line_tokens(2, &line2);
        assert!(
            tokens_comment
                .iter()
                .all(|t| matches!(t.scope, SyntaxScope::Comment | SyntaxScope::CommentBlock)),
            "expected comment tokens after opening /*, got {:?}",
            tokens_comment
        );
        drop(hl);

        // Undo removes `/* ` -> line 2 returns to `let val = 10;` tokens incrementally
        assert!(view.undo());
        let line2_restored = view.buffer.read().get_line_content(2).unwrap();
        let mut hl = view.syntax_highlighter.lock();
        let tokens_code = hl.as_mut().unwrap().get_line_tokens(2, &line2_restored);
        assert!(tokens_code.iter().any(|t| t.scope == SyntaxScope::Keyword));
    }

    #[test]
    fn completion_word_includes_dashes_only_in_css() {
        let text = "  font-fa\n";
        let mut css = EditorView::new(Arc::new(RwLock::new(crate::model::PieceTable::from_str(text))));
        css.language_id = Some("css".to_string());
        css.jump_to_position_and_unfold(Position::new(0, 9));
        assert_eq!(
            css.completion_word_before_cursor(),
            (Position::new(0, 2), "font-fa".to_string())
        );
        let mut js = EditorView::new(Arc::new(RwLock::new(crate::model::PieceTable::from_str(text))));
        js.language_id = Some("javascript".to_string());
        js.jump_to_position_and_unfold(Position::new(0, 9));
        assert_eq!(
            js.completion_word_before_cursor(),
            (Position::new(0, 7), "fa".to_string())
        );
    }

    #[test]
    fn inline_message_shows_at_cursor_until_the_next_key() {
        let buffer = Arc::new(RwLock::new(crate::model::PieceTable::from_str("let total = add(1, 2);\n")));
        let mut view = EditorView::new(buffer);
        view.jump_to_position_and_unfold(Position::new(0, 13));
        view.show_inline_message("No definition found for 'add'");

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("No definition found for 'add'"));

        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.visible_inline_message(), None);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.contains_text("No definition found"));
    }

    #[test]
    fn test_editor_view_phase9_m1_widgets_and_semantic_tokens() {
        let mut view = EditorView::from_str("fn compute(alpha: i32) -> i32 {\n    alpha + 1\n}\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Semantic token overlay layers over syntax highlighter
        view.set_semantic_tokens(vec![crate::syntax::SemanticTokenSpan {
            line: 0,
            start_utf16: 3,
            length_utf16: 7,
            token_type: "function".to_string(),
            modifiers: vec!["defaultLibrary".to_string(), "deprecated".to_string()],
        }]);
        {
            let line0 = view.buffer.read().get_line_content(0).unwrap();
            let mut hl = view.syntax_highlighter.lock();
            let tokens = hl.as_mut().unwrap().get_line_tokens(0, &line0);
            assert!(tokens
                .iter()
                .any(|t| t.start == 3 && t.end == 10 && t.metadata.is_underline()));
        }

        // 2. Rich markdown hover + inlay hints + codelens + document links + signature help + rename + peek render
        view.set_lsp_hover(
            Some(LspHoverInfo {
                contents: "### compute\n\n**Fast** helper\n```rust\nfn compute(alpha: i32) -> i32\n```".to_string(),
                range: Some(Range::new(Position::new(0, 3), Position::new(0, 10))),
                position: Position::new(0, 4),
            }),
            Some(Point::new(120.0, 10.0)),
        );
        view.set_inlay_hints(vec![EditorInlayHint {
            position: Position::new(1, 9),
            label: ": i32".to_string(),
            is_type: true,
            padding_left: true,
            padding_right: false,
            tooltip: None,
            color_swatch: None,
        }]);
        view.set_code_lenses(vec![EditorCodeLens {
            line: 0,
            title: "2 references".to_string(),
            command: Some("editor.action.showReferences".to_string()),
            arguments: vec![],
        }]);
        view.set_document_links(vec![EditorDocumentLink {
            range: Range::new(Position::new(0, 3), Position::new(0, 10)),
            target: "https://example.com/compute".to_string(),
            tooltip: None,
        }]);
        view.set_signature_help(
            Some((
                vec![SignatureEntry {
                    label: "fn compute(alpha: i32) -> i32".to_string(),
                    documentation: Some("Adds 1".to_string()),
                    parameters: vec![SignatureParamInfo {
                        label: "alpha: i32".to_string(),
                        label_offsets: None,
                        documentation: None,
                    }],
                    active_parameter: Some(0),
                }],
                0,
                0,
            )),
            Position::new(0, 11),
        );

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("Fast")));
        assert!(scene.glyph_runs().iter().any(|r| r.text == ": i32"));
        assert!(scene.glyph_runs().iter().any(|r| r.text == "2 references"));

        // 3. Click above-line ViewZone CodeLens -> ExecuteCodeLens action
        let text_area_x = bounds.min_x() + view.gutter_width(&font) + 8.0;
        let zone_h = (font.line_height * 0.9).max(14.0);
        let lens_x = text_area_x + 12.0;
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(lens_x, 4.0), MouseButton::Left)),
            bounds,
        );
        assert!(matches!(
            view.take_last_action(),
            Some(EditorAction::ExecuteCodeLens { command, .. }) if command == "editor.action.showReferences"
        ));

        // 4. Ctrl+Click inside DocumentLink on line 0 (shifted below its above-line CodeLens ViewZone) -> OpenDocumentLink
        view.handle_event(
            &InputEvent::MouseDown(
                MouseEvent::new(
                    Point::new(text_area_x + 4.0 * font.char_width, zone_h + 4.0),
                    MouseButton::Left,
                )
                .with_modifiers(Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                }),
            ),
            bounds,
        );
        assert!(matches!(
            view.take_last_action(),
            Some(EditorAction::OpenDocumentLink { target }) if target == "https://example.com/compute"
        ));

        // 5. F2 -> StartRename, then start_rename + type + Enter -> RenameConfirm
        view.cursor_state.set_primary(Position::new(0, 4));
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::F2,
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(
            view.take_last_action(),
            Some(EditorAction::StartRename(Position::new(0, 4)))
        );
        view.start_rename(Position::new(0, 4), "");
        assert_eq!(view.rename_input.buffer, "compute");
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('2'),
                Modifiers::none(),
            )),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Enter,
                Modifiers::none(),
            )),
            bounds,
        );
        assert!(matches!(
            view.take_last_action(),
            Some(EditorAction::RenameConfirm { new_name, .. }) if new_name == "compute2"
        ));

        // 6. Peek view open, down/enter -> PeekNavigate
        view.open_peek_view(
            PeekKind::References,
            "References",
            0,
            vec![
                PeekLocationItem {
                    uri: "file:///a.rs".to_string(),
                    display_path: "a.rs:1:3".to_string(),
                    range: Range::new(Position::new(0, 3), Position::new(0, 10)),
                    preview_lines: vec![(0, "fn compute(alpha: i32) -> i32 {".to_string())],
                    preview_match_line: 0,
                },
                PeekLocationItem {
                    uri: "file:///b.rs".to_string(),
                    display_path: "b.rs:5:1".to_string(),
                    range: Range::new(Position::new(4, 0), Position::new(4, 7)),
                    preview_lines: vec![(4, "compute(1);".to_string())],
                    preview_match_line: 4,
                },
            ],
        );
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::ArrowDown,
                Modifiers::none(),
            )),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Enter,
                Modifiers::none(),
            )),
            bounds,
        );
        assert!(matches!(
            view.take_last_action(),
            Some(EditorAction::PeekNavigate { uri, .. }) if uri == "file:///b.rs"
        ));
    }

    #[test]
    fn test_editor_view_phase9_m2_snippets_langcfg_sticky_brackets_large_file() {
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let reg = GrammarRegistry::new();

        // 1. Snippets session inside EditorView: mirror updates on edit, Tab/Shift+Tab, Escape
        let mut snip_view = EditorView::from_str("");
        snip_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        assert!(snip_view.insert_snippet("fn ${1:name}() { println!(\"${1}\"); $0 }", None));
        assert!(snip_view.snippet_session.is_some());
        snip_view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('g'),
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(snip_view.text(), "fn g() { println!(\"g\");  }");
        snip_view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Tab,
                Modifiers::none(),
            )),
            bounds,
        );
        // Moved to $0; next Tab finishes snippet session
        snip_view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Tab,
                Modifiers::none(),
            )),
            bounds,
        );
        assert!(snip_view.snippet_session.is_none());

        // 2. LanguageConfiguration Enter auto-indent & surrounding selection wrap
        let mut lc_view = EditorView::from_str("fn outer() {}");
        lc_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        lc_view.cursor_state.set_primary(Position::new(0, 12)); // between { and }
        lc_view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Enter,
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(lc_view.text(), "fn outer() {\n    \n}");
        assert_eq!(lc_view.primary_position(), Position::new(1, 4));

        // Surrounding pair wrap with selection
        let mut wrap_view = EditorView::from_str("hello");
        wrap_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        *wrap_view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(0, 5));
        wrap_view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('('),
                Modifiers::none(),
            )),
            bounds,
        );
        assert_eq!(wrap_view.text(), "(hello)");

        // 3. Sticky Scroll + Rainbow Brackets render & click jump
        let code = "pub mod demo {\n    pub fn calc() {\n        let a = (1 + [2]);\n        let b = a;\n        let c = b;\n    }\n}\n";
        let mut ui_view = EditorView::from_str(code);
        ui_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        ui_view.scroll_top = 2.0;
        let mut scene = Scene::new();
        ui_view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("pub mod demo")));

        ui_view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(100.0, 4.0), MouseButton::Left)),
            bounds,
        );
        assert_eq!(ui_view.primary_position().line, 0);

        // 4. Large file (>= 20 MB or >= 300,000 lines) virtualization: O(1) layout, skipped folding, fast render
        let medium = "pub fn f() -> usize { 42 }\n".repeat(10_000); // ~270 KB, 10k lines (below 20 MB / 300k threshold)
        assert!(!EditorView::from_str(&medium).is_large_file());

        let line = "pub fn f() -> usize { 42 }\n";
        let big = line.repeat(300_000); // >= 300,000 lines
        let mut big_view = EditorView::from_str(&big);
        assert!(big_view.is_large_file());
        big_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        assert!(big_view.folding_model.ranges().is_empty());
        big_view.scroll_top = 250_000.0;
        let mut big_scene = Scene::new();
        big_view.render(bounds, &theme, &font, &mut big_scene);
        // Virtualization is asserted structurally (only the viewport's lines are emitted);
        // the wall-clock frame budget lives in `benches/large_file.rs` (Phase 12 M0/M1), since
        // unoptimized test builds on shared CI runners cannot hold a millisecond budget.
        let big_runs = big_scene.glyph_runs();
        assert!(!big_runs.is_empty());
        assert!(
            big_runs.len() < 2_000,
            "large-file render must be virtualized, emitted {} glyph runs for 300,000 lines",
            big_runs.len()
        );
    }

    #[test]
    fn test_merge_conflict_decorations_codelens_and_inline_blame() {
        let src = "fn main() {\n<<<<<<< HEAD\n    let a = 1;\n=======\n    let a = 2;\n>>>>>>> feat\n}\n";
        let mut view = EditorView::from_str(src);
        assert_eq!(view.merge_conflicts.len(), 1);
        assert_eq!(view.merge_code_lenses.len(), 4);

        let mut blame = HashMap::new();
        blame.insert(2usize, "Alice, 5 minutes ago • Fix conflict".to_string());
        view.set_blame_annotations(blame);
        view.set_inline_blame_enabled(true);
        view.cursor_state.set_primary(Position::new(2, 0));

        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text == "Accept Current Change"));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text == "Accept Incoming Change"));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Alice, 5 minutes ago")));

        // Click first CodeLens ("Accept Current Change") on line 1
        let text_area_x = bounds.min_x() + view.gutter_width(&font) + 8.0;
        let line1_vis = view.buffer.read().get_line_content(1).unwrap().chars().count();
        let lens_x = text_area_x + (line1_vis as f32 + 2.5) * font.char_width;
        let line1_y = font.line_height * 1.5;
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(lens_x, line1_y), MouseButton::Left)),
            bounds,
        );
        assert!(matches!(
            view.take_last_action(),
            Some(EditorAction::ExecuteCodeLens { command, .. })
                if command == "merge-conflict.accept.current"
        ));
    }

    #[test]
    fn test_editor_ime_preedit_render_cancel_and_cjk_cursor_area() {
        let mut view = EditorView::from_str("ab");
        view.set_primary_position(Position::new(0, 1));
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        assert_eq!(
            view.handle_event(&InputEvent::ImeEnabled, bounds),
            EventResult::Consumed
        );
        assert!(view.ime_enabled);

        let before_area = view.ime_cursor_area(bounds, &font).unwrap();
        let initial_undo_len = view.undo_stack.past_len();

        // Start CJK + emoji preedit with selected sub-range ("中🚀")
        assert_eq!(
            view.handle_event(
                &InputEvent::ImePreedit {
                    text: "中🚀x".to_string(),
                    cursor: Some((0, "中🚀".len())),
                },
                bounds,
            ),
            EventResult::Consumed
        );
        // Must NOT touch PieceTable or undo stack before Commit
        assert_eq!(view.text(), "ab");
        assert_eq!(view.undo_stack.past_len(), initial_undo_len);

        // Cursor area advances by wide display columns (中=2 + 🚀=2 => 4 cells)
        let during_area = view.ime_cursor_area(bounds, &font).unwrap();
        assert!(
            (during_area.min_x() - (before_area.min_x() + 4.0 * font.char_width)).abs() < 0.01
        );

        // Scene renders inline preedit, splits/shifts trailing "b", and emits underline quads
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("中🚀x"));
        assert!(scene.contains_text("a"));
        assert!(scene.contains_text("b"));
        let runs = scene.glyph_runs();
        let b_run = runs.iter().find(|r| r.text == "b").unwrap();
        let a_run = runs.iter().find(|r| r.text == "a").unwrap();
        // "b" is shifted past "中🚀x" (2 + 2 + 1 = 5 display columns)
        assert!(b_run.origin.x >= a_run.origin.x + 6.0 * font.char_width - 0.1);
        // Base 1px underline + 2.5px thick sub-range underline present
        assert!(scene.quads().iter().any(|q| (q.bounds.height() - 1.0).abs() < 0.01));
        assert!(scene.quads().iter().any(|q| (q.bounds.height() - 2.5).abs() < 0.01));

        // Empty preedit cancels cleanly
        assert_eq!(
            view.handle_event(
                &InputEvent::ImePreedit {
                    text: String::new(),
                    cursor: None,
                },
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(view.ime_composition.is_none());
        assert_eq!(view.text(), "ab");
    }

    #[test]
    fn test_editor_ime_commit_replaces_multicursors_as_single_undo_step() {
        let mut view = EditorView::from_str("foo one\nfoo two\n");
        // Select "one" on line 0 and add cursor at end of "two" on line 1
        view.cursor_state.selections = vec![
            Selection::new(Position::new(0, 4), Position::new(0, 7)),
            Selection::new(Position::new(1, 4), Position::new(1, 7)),
        ];
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);

        view.handle_event(
            &InputEvent::ImePreedit {
                text: "漢字".to_string(),
                cursor: Some((0, "漢字".len())),
            },
            bounds,
        );
        assert_eq!(view.text(), "foo one\nfoo two\n");

        assert_eq!(
            view.handle_event(&InputEvent::ImeCommit("漢字".to_string()), bounds),
            EventResult::Consumed
        );
        assert!(view.ime_composition.is_none());
        assert_eq!(view.text(), "foo 漢字\nfoo 漢字\n");

        // Single undo restores both replacements atomically
        assert!(view.undo());
        assert_eq!(view.text(), "foo one\nfoo two\n");
    }

    #[test]
    fn test_editor_accessibility_visible_window_selection_and_live_line() {
        let mut view = EditorView::from_str("alpha\nbeta\ngamma\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 100.0);
        let font = FontMetrics::default_monospace();

        view.cursor_state.selections =
            vec![Selection::new(Position::new(0, 1), Position::new(0, 4))];
        let node0 = view.accessibility_node("editor-1", bounds, &font);
        assert_eq!(node0.role, AccessibleRole::TextEditor);
        assert!(node0.value.as_deref().unwrap().contains("alpha"));
        assert_eq!(
            node0.text_selection,
            Some(AccessibleTextSelection { anchor: 1, focus: 4 })
        );
        // First capture establishes baseline without spamming live-line announcement
        assert!(node0.find_by_id("editor-1-live-line").is_none());

        // Move caret to line 1 -> emits polite live region with line text
        view.set_primary_position(Position::new(1, 2));
        let node1 = view.accessibility_node("editor-1", bounds, &font);
        let live = node1.find_by_id("editor-1-live-line").unwrap();
        assert_eq!(live.live, Some(AccessibleLive::Polite));
        assert_eq!(live.name, "Line 2: beta");

        // Turning off accessibility support suppresses visible text & selection
        view.accessibility_support = AccessibilitySupport::Off;
        let node_off = view.accessibility_node("editor-1", bounds, &font);
        assert!(node_off.value.is_none());
        assert!(node_off.text_selection.is_none());
        assert!(node_off.find_by_id("editor-1-live-line").is_none());
    }

    #[test]
    fn test_editor_cursor_shape_and_blink_visibility() {
        let mut view = EditorView::from_str("fn main() {}\n");
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
        let font = FontMetrics::default_monospace();
        let gutter_w = view.gutter_width(&font);

        // Gutter -> Default, code content -> Text (I-beam), minimap -> Default
        assert_eq!(
            view.cursor_shape_at(Point::new(10.0, 40.0), bounds, &font),
            CursorShape::Default
        );
        assert_eq!(
            view.cursor_shape_at(Point::new(gutter_w + 40.0, 40.0), bounds, &font),
            CursorShape::Text
        );
        if let Some(mm) = view.minimap_rect_with_gutter(bounds, gutter_w) {
            assert_eq!(
                view.cursor_shape_at(
                    Point::new(mm.min_x() + mm.width() * 0.5, mm.min_y() + mm.height() * 0.5),
                    bounds,
                    &font
                ),
                CursorShape::Default
            );
        }

        // Find widget input -> Text, button -> Pointer
        view.open_find();
        let fr = view.find_replace.compute_layout(bounds, &font);
        assert_eq!(
            view.cursor_shape_at(
                Point::new(
                    fr.find_input_rect.min_x() + fr.find_input_rect.width() * 0.5,
                    fr.find_input_rect.min_y() + fr.find_input_rect.height() * 0.5,
                ),
                bounds,
                &font,
            ),
            CursorShape::Text
        );
        assert_eq!(
            view.cursor_shape_at(
                Point::new(
                    fr.close_rect.min_x() + fr.close_rect.width() * 0.5,
                    fr.close_rect.min_y() + fr.close_rect.height() * 0.5,
                ),
                bounds,
                &font,
            ),
            CursorShape::Pointer
        );

        // Toggle caret blink off hides cursor quad in scene, typing turns blink back on
        let theme = WorkbenchThemeStyles::dark_default();
        view.cursor_blink_visible = false;
        let mut scene_off = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_off);
        view.cursor_blink_visible = true;
        let mut scene_on = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_on);
        assert!(scene_on.nodes().len() > scene_off.nodes().len());
    }

    #[test]
    fn test_editor_decorations_live_rendering_and_lifecycle() {
        let mut view = EditorView::from_str("let alpha = 1;\nlet beta = 2;\nlet gamma = 3;\n");
        let bg_color = Rgba::new(0.9, 0.1, 0.1, 0.25);
        let fg_color = Rgba::new(0.1, 0.85, 0.2, 1.0);
        let border_color = Rgba::new(0.95, 0.55, 0.05, 1.0);
        let before_bg = Rgba::new(0.2, 0.3, 0.9, 0.4);
        let after_color = Rgba::new(1.0, 0.35, 0.35, 1.0);
        let ruler_color = Rgba::new(0.8, 0.2, 0.9, 1.0);

        view.set_decoration_type(
            "error-lens",
            DecorationTypeOptions {
                background_color: Some(bg_color),
                color: Some(fg_color),
                border_color: Some(border_color),
                border_width: 2.0,
                is_whole_line: true,
                overview_ruler_color: Some(ruler_color),
                overview_ruler_lane: Some(7),
                before: Some(DecorationAttachmentStyle {
                    content_text: Some("[!]".to_string()),
                    color: Some(Rgba::white()),
                    background_color: Some(before_bg),
                    ..Default::default()
                }),
                after: Some(DecorationAttachmentStyle {
                    content_text: None,
                    color: Some(after_color),
                    background_color: None,
                    margin: Some("0 0 0 1em".to_string()),
                    font_style: Some("italic".to_string()),
                    font_weight: None,
                }),
                opacity: None,
                text_decoration: Some("underline".to_string()),
            },
        );

        view.set_decorations(
            "error-lens",
            vec![EditorDecorationItem {
                range: Range::new(Position::new(1, 4), Position::new(1, 8)),
                hover_message: Some("unused variable".to_string()),
                render_options_override: Some(DecorationTypeOptions {
                    after: Some(DecorationAttachmentStyle {
                        content_text: Some("unused variable: beta".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            }],
        );
        assert_eq!(view.active_decoration_count(), 1);
        assert_eq!(view.decorations_for_type("error-lens").len(), 1);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // 1. Background + border quad emitted
        assert!(
            scene.quads().iter().any(|q| {
                q.background == Some(bg_color)
                    && q.border_color == Some(border_color)
                    && (q.border_width.top - 2.0).abs() < 1e-4
            }),
            "expected whole-line decoration background+border quad"
        );
        // 2. Foreground color override + underline applied on decorated line
        assert!(
            scene.glyph_runs().iter().any(|r| {
                r.text.contains("let beta = 2;") && r.color == fg_color && r.underline
            }),
            "expected foreground color override and underline on decorated line"
        );
        // 3. Inline `before` virtual text and background pill emitted
        assert!(
            scene.quads().iter().any(|q| q.background == Some(before_bg)),
            "expected before-attachment background quad"
        );
        assert!(
            scene.glyph_runs().iter().any(|r| r.text == "[!]"),
            "expected before-attachment GlyphRun"
        );
        // 4. Inline `after` virtual text (Error Lens style) inherits base color + italic
        assert!(
            scene.glyph_runs().iter().any(|r| {
                r.text == "unused variable: beta" && r.color == after_color && r.italic
            }),
            "expected after-attachment GlyphRun with inherited color and italic style"
        );
        // 5. Overview ruler marker emitted on vertical scrollbar track
        let vtrack = view.vertical_scrollbar_rect(bounds, view.gutter_width(&font)).unwrap();
        assert!(
            scene.quads().iter().any(|q| {
                q.background == Some(ruler_color)
                    && q.bounds.min_x() >= vtrack.min_x()
                    && q.bounds.max_x() <= vtrack.max_x()
            }),
            "expected overview ruler tick quad inside vertical scrollbar track"
        );

        // Empty vec removes active decorations for key
        view.set_decorations("error-lens", Vec::new());
        assert_eq!(view.active_decoration_count(), 0);
        assert!(view.decorations_for_type("error-lens").is_empty());

        // Re-adding still uses stored decoration type; remove_decoration_type removes both
        view.set_decorations(
            "error-lens",
            vec![EditorDecorationItem {
                range: Range::new(Position::new(0, 0), Position::new(0, 3)),
                hover_message: None,
                render_options_override: None,
            }],
        );
        assert_eq!(view.active_decoration_count(), 1);
        view.remove_decoration_type("error-lens");
        assert_eq!(view.active_decoration_count(), 0);

        view.set_decorations(
            "temp",
            vec![EditorDecorationItem {
                range: Range::new(Position::new(0, 0), Position::new(0, 1)),
                hover_message: None,
                render_options_override: None,
            }],
        );
        assert_eq!(view.active_decoration_count(), 1);
        view.clear_all_decorations();
        assert_eq!(view.active_decoration_count(), 0);
    }

    #[test]
    fn test_editor_comment_threads_rendering() {
        let mut view = EditorView::from_str("fn main() {\n    println!(\"hi\");\n}\n");
        view.set_comment_threads(vec![
            EditorCommentThread {
                id: "t1".to_string(),
                controller_id: "pr-review".to_string(),
                line: 1,
                label: Some("Needs changes".to_string()),
                author: "alice".to_string(),
                body: "Consider using tracing::info! instead.".to_string(),
                comment_count: 2,
                collapsed: false,
            },
            EditorCommentThread {
                id: "t2".to_string(),
                controller_id: "pr-review".to_string(),
                line: 0,
                label: Some("Hidden label".to_string()),
                author: "bob".to_string(),
                body: "Collapsed body should not render.".to_string(),
                comment_count: 3,
                collapsed: true,
            },
        ]);
        assert_eq!(view.comment_threads().len(), 2);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 320.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Gutter badges rendered for both anchored lines (line 0 count=3, line 1 count=2)
        let gutter_w = view.gutter_width(&font);
        let gutter_badges: Vec<&GlyphRun> = scene
            .glyph_runs()
            .into_iter()
            .filter(|r| r.origin.x < bounds.min_x() + gutter_w && r.color == Rgba::white())
            .collect();
        assert!(
            gutter_badges.iter().any(|r| r.text == "2"),
            "expected gutter badge for thread t1"
        );
        assert!(
            gutter_badges.iter().any(|r| r.text == "3"),
            "expected gutter badge for collapsed thread t2"
        );

        // Expanded thread renders author, label, and body in callout box
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("alice")));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Needs changes")));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Consider using tracing::info! instead.")));

        // Collapsed thread must NOT render its callout body or author
        assert!(!scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Collapsed body should not render.")));
        assert!(!scene.glyph_runs().iter().any(|r| r.text.contains("bob")));
    }

    #[test]
    fn test_reveal_range_insert_snippet_at_eol_and_selections() {
        // 1. reveal_range modes (0=Default, 1=InCenter, 2=InCenterIfOutsideViewport, 3=AtTop)
        let many_lines: String = (0..100)
            .map(|i| format!("line_{i:03}_content_{}", "x".repeat(120)))
            .collect::<Vec<_>>()
            .join("\n");
        let mut view = EditorView::from_str(&many_lines);
        // Without prior render, uses 30-line default viewport
        view.reveal_range(Range::new(Position::new(50, 0), Position::new(50, 5)), 0);
        assert!((view.scroll_top - 21.0).abs() < 1e-3, "got {}", view.scroll_top);

        // InCenter (1)
        view.reveal_range(Range::new(Position::new(50, 0), Position::new(50, 5)), 1);
        assert!((view.scroll_top - 35.0).abs() < 1e-3, "got {}", view.scroll_top);

        // InCenterIfOutsideViewport (2): line 42 is already inside [35, 65) -> unchanged
        view.reveal_range(Range::new(Position::new(42, 0), Position::new(42, 5)), 2);
        assert!((view.scroll_top - 35.0).abs() < 1e-3, "got {}", view.scroll_top);

        // InCenterIfOutsideViewport (2): line 80 is outside -> centers around 80 (80 - 15 = 65)
        view.reveal_range(Range::new(Position::new(80, 0), Position::new(80, 5)), 2);
        assert!((view.scroll_top - 65.0).abs() < 1e-3, "got {}", view.scroll_top);

        // AtTop (3) + horizontal scroll for far column
        view.reveal_range(Range::new(Position::new(12, 110), Position::new(12, 115)), 3);
        assert!((view.scroll_top - 12.0).abs() < 1e-3, "got {}", view.scroll_top);
        assert!(view.scroll_left > 0.0, "expected horizontal scroll_left > 0");

        // 2. insert_snippet_at with explicit range replacement and clamping
        let mut snip_view = EditorView::from_str("hello world\nsecond line");
        assert!(snip_view.insert_snippet_at(
            "fn ${1:name}() {}",
            Some(Range::new(Position::new(0, 6), Position::new(0, 11))),
        ));
        assert_eq!(snip_view.text(), "hello fn name() {}\nsecond line");
        // Active tabstop selects "name"
        assert_eq!(snip_view.cursor_state.primary().start(), Position::new(0, 9));
        assert_eq!(snip_view.cursor_state.primary().end(), Position::new(0, 13));

        // 3. set_end_of_line with and without attached TextDocument
        let mut standalone = EditorView::from_str("a\nb\n");
        assert_eq!(standalone.end_of_line(), EndOfLine::Lf);
        assert!(!standalone.set_end_of_line(EndOfLine::Lf));
        assert!(standalone.set_end_of_line(EndOfLine::Crlf));
        assert_eq!(standalone.end_of_line(), EndOfLine::Crlf);
        assert!(!standalone.set_end_of_line(EndOfLine::Crlf));

        let doc = Arc::new(RwLock::new(TextDocument::new("a\nb\n", None, Some("plaintext"))));
        let mut doc_view = EditorView::from_document(Arc::clone(&doc));
        assert!(!doc.read().is_dirty);
        assert!(doc_view.set_end_of_line(EndOfLine::Crlf));
        assert_eq!(doc.read().eol, EndOfLine::Crlf);
        assert!(doc.read().is_dirty);
        assert!(!doc_view.set_end_of_line(EndOfLine::Crlf));

        // 4. set_selections_ranges clamps out-of-bounds endpoints & keeps secondary cursors
        let mut sel_view = EditorView::from_str("abc\ndefgh");
        sel_view.set_selections_ranges(vec![
            (Position::new(0, 1), Position::new(0, 99)),
            (Position::new(99, 50), Position::new(1, 2)),
        ]);
        assert_eq!(sel_view.cursor_state.selections.len(), 2);
        assert_eq!(
            sel_view.cursor_state.selections[0],
            Selection::new(Position::new(0, 1), Position::new(0, 3))
        );
        assert_eq!(
            sel_view.cursor_state.selections[1],
            Selection::new(Position::new(1, 5), Position::new(1, 2))
        );
    }

    #[test]
    fn test_m4_1_buffer_perf_crlf_undo_dirty_encoding_save_and_binary_viewer() {
        // 1. Thresholds & maxTokenizationLineLength defaults
        let mut view = EditorView::from_str("fn foo<'a>(s: &'a str) {\n    let raw = r#\"{\"#;\n}\n");
        assert_eq!(view.max_tokenization_line_length, DEFAULT_MAX_TOKENIZATION_LINE_LENGTH);
        assert_eq!(view.large_file_byte_threshold, 20 * 1024 * 1024);
        assert_eq!(view.large_file_line_threshold, 300_000);

        // 2. Zero-to_string matching_bracket_pair handling Rust lifetimes & raw strings
        view.set_primary_position(Position::new(0, 23)); // '{'
        let pair = view.matching_bracket_pair().expect("matching brace pair");
        assert_eq!(pair.0, Position::new(0, 23));
        assert_eq!(pair.1, Position::new(2, 0));
        // Backward scan from '}' skips raw string r#"{"#
        view.set_primary_position(Position::new(2, 0));
        let back_pair = view.matching_bracket_pair().expect("backward brace match");
        assert_eq!(back_pair.0, Position::new(2, 0));
        assert_eq!(back_pair.1, Position::new(0, 23));

        // 3. Oversized line > max_tokenization_line_length skips tokenization cleanly
        let long_line = "let x = 1; ".repeat(2_000); // 22,000 bytes > 20,000
        let mut long_view = EditorView::from_str(&long_line);
        let reg = GrammarRegistry::new();
        long_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        let mut long_scene = Scene::new();
        long_view.render(
            Rect::from_xywh(0.0, 0.0, 800.0, 200.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut long_scene,
        );
        assert!(!long_scene.glyph_runs().is_empty());

        // 4. Incremental merge-conflict detection without full-buffer copy
        let mut mc_view = EditorView::from_str("fn main() {\n}\n");
        assert!(mc_view.merge_conflicts.is_empty());
        mc_view.set_primary_position(Position::new(1, 0));
        mc_view.insert_text("<<<<<<< HEAD\nlet a = 1;\n=======\nlet a = 2;\n>>>>>>> feat\n");
        assert_eq!(mc_view.merge_conflicts.len(), 1);
        assert!(mc_view.undo());
        assert!(mc_view.merge_conflicts.is_empty());

        // 5. CRLF-preserving Enter + saved-version is_dirty clearing on undo/redo
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_m4_1_save_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let sjis_path = tmp_dir.join("japanese.rs");
        let doc = Arc::new(RwLock::new(TextDocument::new(
            "fn main() {\r\n    let s = \"日本語\";   \r\n}\r\n\r\n",
            Some(sjis_path.clone()),
            Some("rust"),
        )));
        doc.write().encoding = crate::document::TextEncoding::ShiftJis;
        let mut doc_view = EditorView::from_document(Arc::clone(&doc));
        assert_eq!(doc_view.end_of_line(), EndOfLine::Crlf);
        assert!(!doc_view.is_dirty());

        // Enter inside CRLF document inserts CRLF and never splits CRLF
        doc_view.set_primary_position(Position::new(0, 11));
        doc_view.handle_enter_with_language_config();
        assert!(!doc_view.buffer.read().has_split_crlf());
        assert_eq!(doc_view.buffer.read().detect_eol_counts().1, 0);
        assert!(doc_view.is_dirty());

        // Undo back to saved state clears `is_dirty`, redo restores dirty
        assert!(doc_view.undo());
        assert!(!doc_view.is_dirty());
        assert!(doc_view.redo());
        assert!(doc_view.is_dirty());
        assert!(doc_view.undo());
        assert!(!doc_view.is_dirty());

        // save_async honors TextDocument.encoding (Shift-JIS) & save formatting hooks
        doc_view.trim_trailing_whitespace_on_save = true;
        doc_view.trim_final_newlines_on_save = true;
        doc_view.insert_final_newline_on_save = true;
        let fs = FileSystemService::new();
        {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut fut = std::pin::pin!(doc_view.save_async(&fs));
            match std::future::Future::poll(fut.as_mut(), &mut cx) {
                std::task::Poll::Ready(res) => {
                    res.unwrap();
                }
                std::task::Poll::Pending => panic!("save_async unexpectedly returned Pending"),
            }
        }
        assert!(!doc_view.is_dirty());
        let saved_bytes = std::fs::read(&sjis_path).unwrap();
        let (decoded, used_enc) = crate::document::TextEncoding::decode(
            &saved_bytes,
            Some(crate::document::TextEncoding::ShiftJis),
        )
        .unwrap();
        assert_eq!(used_enc, crate::document::TextEncoding::ShiftJis);
        assert_eq!(decoded, "fn main() {\r\n    let s = \"日本語\";\r\n}\r\n");

        // 6. Read-only binary / hex viewer fallback blocks mutations cleanly
        let mut bin_view =
            EditorView::from_binary_bytes(b"\x7FELF\x00\x01\x02\x00BIN!".to_vec(), None);
        assert!(bin_view.is_binary_viewer());
        assert!(bin_view.is_read_only);
        let before_dump = bin_view.text();
        assert!(before_dump.contains("00000000  "));
        assert!(before_dump.contains("7f 45 4c 46"));
        bin_view.insert_text("SHOULD_NOT_EDIT");
        bin_view.delete_backwards();
        bin_view.delete_lines();
        assert_eq!(bin_view.text(), before_dump);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_m4_1_treesitter_incremental_no_double_copy() {
        let mut view = EditorView::from_str("fn alpha() -> i32 {\n    let x = 1;\n    x\n}\n");
        let reg = GrammarRegistry::new();
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme, &reg);

        // Render/tokenize initial state
        let mut scene = Scene::new();
        view.render(
            Rect::from_xywh(0.0, 0.0, 800.0, 200.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );

        // Apply incremental edits: insert, delete, multiline insert, undo, redo
        view.set_primary_position(Position::new(1, 13));
        view.insert_text(" + 41");
        assert_eq!(
            view.ts_text_cache.lock().as_deref(),
            Some("fn alpha() -> i32 {\n    let x = 1 + 41;\n    x\n}\n")
        );

        view.delete_backwards();
        view.delete_backwards();
        view.insert_text("99\n    let y = x;");
        assert_eq!(view.ts_text_cache.lock().as_deref(), Some(view.text().as_str()));

        assert!(view.undo());
        assert_eq!(view.ts_text_cache.lock().as_deref(), Some(view.text().as_str()));
        assert!(view.redo());
        assert_eq!(view.ts_text_cache.lock().as_deref(), Some(view.text().as_str()));

        // Verify syntax tokens on modified line reflect valid Rust highlighting
        let line1 = view.buffer.read().get_line_content(1).unwrap();
        let mut hl = view.syntax_highlighter.lock();
        let tokens = hl.as_mut().unwrap().get_line_tokens(1, &line1);
        assert!(!tokens.is_empty());
    }

    #[test]
    fn test_m4_2_navigation_word_subword_scroll_smart_home_brackets_drag_and_chords() {
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 200.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Word nav & deletion + custom wordSeparators
        let mut view = EditorView::from_str("    foo-bar baz_qux");
        view.is_focused = true;
        view.set_primary_position(Position::new(0, 0));
        // Smart Home toggles between col 0 and first non-whitespace (col 4)
        view.move_cursor_home(false);
        assert_eq!(view.primary_position(), Position::new(0, 4));
        view.move_cursor_home(false);
        assert_eq!(view.primary_position(), Position::new(0, 0));

        // Ctrl+Right / Ctrl+Left word motions (default separators treat '-' as separator)
        view.move_cursor_word_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 7)); // end of "foo"
        view.move_cursor_word_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 8)); // after "-"
        view.move_cursor_word_right(true);
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 8));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 11)); // selected "bar"

        // Arrow selection collapse (Left collapses to start, Right collapses to end)
        view.move_cursor_left(false);
        assert_eq!(view.primary_position(), Position::new(0, 8));
        *view.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 8), Position::new(0, 11));
        view.move_cursor_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 11));

        // Custom wordSeparators removing '-' makes "foo-bar" a single word
        view.set_word_separators("`~!@#$%^&*()=+[{]}\\|;:'\",.<>/?");
        view.set_primary_position(Position::new(0, 4));
        view.move_cursor_word_right(false);
        assert_eq!(view.primary_position(), Position::new(0, 11));

        // Ctrl+Backspace / Ctrl+Delete
        view.set_word_separators(DEFAULT_WORD_SEPARATORS);
        view.set_primary_position(Position::new(0, 11));
        assert!(view.delete_word_left()); // deletes "bar"
        assert_eq!(view.text(), "    foo- baz_qux");
        assert!(view.delete_word_right()); // deletes " baz_qux" or whitespace+word
        assert_eq!(view.text(), "    foo-");

        // 2. CamelCase / snake_case subword navigation & deletion
        let mut sub = EditorView::from_str("parseHTTPResponse_v2");
        sub.set_primary_position(Position::new(0, 0));
        sub.move_cursor_word_part_right(false);
        assert_eq!(sub.primary_position(), Position::new(0, 5)); // after "parse"
        sub.move_cursor_word_part_right(false);
        assert_eq!(sub.primary_position(), Position::new(0, 9)); // after "HTTP"
        sub.move_cursor_word_part_right(false);
        assert_eq!(sub.primary_position(), Position::new(0, 17)); // after "Response"
        sub.move_cursor_word_part_left(false);
        assert_eq!(sub.primary_position(), Position::new(0, 9));
        assert!(sub.delete_word_part_left()); // deletes "HTTP"
        assert_eq!(sub.text(), "parseResponse_v2");
        assert!(sub.delete_word_part_right()); // deletes "Response"
        assert_eq!(sub.text(), "parse_v2");

        // 3. PageUp/Down, Ctrl+Home/End, Ctrl+Up/Down viewport scroll, Ctrl+L, Ctrl+Enter, Ctrl+Shift+Enter
        let many: String = (0..60).map(|i| format!("line {i}\n")).collect();
        let mut nav = EditorView::from_str(&many);
        nav.is_focused = true;
        let mut scene = Scene::new();
        nav.render(bounds, &theme, &font, &mut scene);
        nav.set_primary_position(Position::new(0, 0));
        nav.move_cursor_page_down(false);
        let after_pgdn = nav.primary_position().line;
        assert!(after_pgdn >= 5, "expected PageDown to advance lines, got {after_pgdn}");
        nav.move_cursor_page_up(false);
        assert_eq!(nav.primary_position().line, 0);

        nav.move_cursor_document_end(false);
        assert_eq!(nav.primary_position().line, 60);
        nav.move_cursor_document_start(true);
        assert_eq!(nav.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(nav.cursor_state.primary().end().line, 60);

        nav.scroll_top = 5.0;
        nav.scroll_viewport_lines(2.0);
        assert!((nav.scroll_top - 7.0).abs() < 1e-3);
        nav.scroll_viewport_lines(-3.0);
        assert!((nav.scroll_top - 4.0).abs() < 1e-3);

        // Ctrl+L select line (repeated calls expand line by line)
        let mut line_v = EditorView::from_str("first\nsecond\nthird");
        line_v.set_primary_position(Position::new(0, 2));
        line_v.select_line();
        assert_eq!(line_v.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(line_v.cursor_state.primary().end(), Position::new(1, 0));
        line_v.select_line();
        assert_eq!(line_v.cursor_state.primary().end(), Position::new(2, 0));

        // Ctrl+Enter (insert line below) & Ctrl+Shift+Enter (insert line above)
        let mut ins_v = EditorView::from_str("    alpha\n    beta");
        ins_v.set_primary_position(Position::new(0, 6));
        assert!(ins_v.insert_line_below());
        assert_eq!(ins_v.text(), "    alpha\n    \n    beta");
        assert_eq!(ins_v.primary_position(), Position::new(1, 4));
        assert!(ins_v.insert_line_above());
        assert_eq!(ins_v.text(), "    alpha\n    \n    \n    beta");
        assert_eq!(ins_v.primary_position(), Position::new(1, 4));

        // 4. Ctrl+Shift+\ jump to matching bracket
        let mut br = EditorView::from_str("fn f() {\n    call(1);\n}");
        br.set_primary_position(Position::new(0, 7)); // '{'
        assert!(br.jump_to_matching_bracket());
        assert_eq!(br.primary_position(), Position::new(2, 0));
        assert!(br.jump_to_matching_bracket());
        assert_eq!(br.primary_position(), Position::new(0, 7));

        // 5. Drag-and-drop selected text (move & Ctrl-copy)
        let mut dnd = EditorView::from_str("hello world!");
        *dnd.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(0, 5)); // "hello"
        assert!(dnd.drag_drop_selection(Position::new(0, 11), false));
        assert_eq!(dnd.text(), " worldhello!");
        assert!(dnd.drag_drop_selection(Position::new(0, 0), true)); // copy "hello" to start
        assert_eq!(dnd.text(), "hello worldhello!");

        // 6. cursorUndo (Ctrl+U) & cursorRedo (Ctrl+Shift+U) via handle_event
        let ctrl_mod = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let ctrl_shift_mod = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::none()
        };
        let shift_alt_mod = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::none()
        };
        let mut cu = EditorView::from_str("abcdef");
        cu.is_focused = true;
        cu.set_primary_position(Position::new(0, 0));
        let key_right = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowRight,
            Modifiers::none(),
        ));
        cu.handle_event(&key_right, bounds);
        cu.handle_event(&key_right, bounds);
        assert_eq!(cu.primary_position(), Position::new(0, 2));
        let ctrl_u = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('u'),
            ctrl_mod,
        ));
        cu.handle_event(&ctrl_u, bounds);
        assert_eq!(cu.primary_position(), Position::new(0, 1));
        let ctrl_shift_u = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('u'),
            ctrl_shift_mod,
        ));
        cu.handle_event(&ctrl_shift_u, bounds);
        assert_eq!(cu.primary_position(), Position::new(0, 2));

        // 7. Shift+Alt+A block comment, Ctrl+K Ctrl+F format selection, format-on-type, linked editing
        let mut adv = EditorView::from_str("let x = 1;\n<div>hello</div>");
        adv.custom_comment_config = Some(CommentConfig::line_and_block("//", "/*", "*/"));
        adv.is_focused = true;
        *adv.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 4), Position::new(0, 9));
        let shift_alt_a = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('a'),
            shift_alt_mod,
        ));
        adv.handle_event(&shift_alt_a, bounds);
        assert_eq!(adv.buffer.read().get_line_content(0).as_deref(), Some("let /* x = 1 */;"));

        // Ctrl+K Ctrl+F chord emits format selection request + command
        let ctrl_k = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('k'),
            ctrl_mod,
        ));
        let ctrl_f = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Char('f'),
            ctrl_mod,
        ));
        adv.handle_event(&ctrl_k, bounds);
        adv.handle_event(&ctrl_f, bounds);
        assert!(adv.take_format_selection_request().is_some());
        assert_eq!(
            adv.take_last_action(),
            Some(EditorAction::ExecuteCommand(
                "editor.action.formatSelection".to_string()
            ))
        );

        // Format-on-type hook
        adv.format_on_type_enabled = true;
        adv.set_primary_position(Position::new(0, 16));
        adv.handle_char_input_with_brackets(";");
        assert!(matches!(adv.take_format_on_type_request(), Some((_, ';'))));
        assert_eq!(
            adv.take_last_action(),
            Some(EditorAction::ExecuteCommand(
                "editor.action.formatOnType".to_string()
            ))
        );

        // Linked editing mirrors edits across sibling tag ranges
        let mut linked = EditorView::from_str("<div>hello</div>");
        linked.set_linked_editing_ranges(vec![
            Range::new(Position::new(0, 1), Position::new(0, 4)),
            Range::new(Position::new(0, 12), Position::new(0, 15)),
        ]);
        *linked.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 1), Position::new(0, 4));
        linked.insert_text("section");
        assert_eq!(linked.text(), "<section>hello</section>");
    }

    #[test]
    fn test_m4_2_editing_commands_transform_sort_dedupe_join_transpose_overtype_autoindent() {
        // 1. Join lines
        let mut v = EditorView::from_str("hello\n    world\n  again");
        *v.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(2, 5));
        assert!(v.join_lines());
        assert_eq!(v.text(), "hello world again");

        // 2. Sort lines asc / desc & delete duplicate lines
        let mut s = EditorView::from_str("cherry\napple\nbanana\napple\ncherry");
        *s.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(4, 6));
        assert!(s.sort_lines_ascending());
        assert_eq!(s.text(), "apple\napple\nbanana\ncherry\ncherry");
        *s.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(4, 6));
        assert!(s.delete_duplicate_lines());
        assert_eq!(s.text(), "apple\nbanana\ncherry");
        *s.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(2, 6));
        assert!(s.sort_lines_descending());
        assert_eq!(s.text(), "cherry\nbanana\napple");

        // 3. Transform case (upper, lower, title, snake, camel, kebab)
        let cases = [
            (TransformCaseKind::Upper, "helloWorld", "HELLOWORLD"),
            (TransformCaseKind::Lower, "HelloWorld", "helloworld"),
            (TransformCaseKind::Title, "hello world", "Hello World"),
            (TransformCaseKind::Snake, "parseHTTPResponse", "parse_http_response"),
            (TransformCaseKind::Camel, "parse_http_response", "parseHttpResponse"),
            (TransformCaseKind::Kebab, "parseHTTPResponse", "parse-http-response"),
        ];
        for (kind, input, expected) in cases {
            let mut tv = EditorView::from_str(input);
            *tv.cursor_state.primary_mut() =
                Selection::new(Position::new(0, 0), Position::new(0, input.len()));
            assert!(tv.transform_case(kind));
            assert_eq!(tv.text(), expected, "transform_case({:?}) failed", kind);
        }

        // 4. Transpose characters
        let mut tr = EditorView::from_str("ab");
        tr.set_primary_position(Position::new(0, 1));
        assert!(tr.transpose_characters());
        assert_eq!(tr.text(), "ba");
        assert_eq!(tr.primary_position(), Position::new(0, 2));

        // 5. Overtype mode
        let mut ov = EditorView::from_str("hello");
        ov.set_overtype_mode(true);
        ov.set_primary_position(Position::new(0, 1));
        ov.handle_char_input_with_brackets("a");
        ov.handle_char_input_with_brackets("p");
        assert_eq!(ov.text(), "haplo");

        // 6. Auto-indent on multiline paste & auto-outdent on '}'
        let mut ai = EditorView::from_str("fn main() {\n    \n}");
        ai.set_primary_position(Position::new(1, 4));
        let clip = "  let a = 1;\n    let b = 2;";
        ai.clipboard_write = None;
        *ai.clipboard_buffer.lock() = clip.to_string();
        assert!(ai.paste());
        assert_eq!(ai.text(), "fn main() {\n    let a = 1;\n      let b = 2;\n}");

        let mut od = EditorView::from_str("fn f() {\n    ");
        od.set_primary_position(Position::new(1, 4));
        od.handle_char_input_with_brackets("}");
        assert_eq!(od.text(), "fn f() {\n}");

        // 7. trimTrailingWhitespace / insertFinalNewline / trimFinalNewlines
        let mut ws = EditorView::from_str("a   \nb\t \n\n\n");
        assert!(ws.trim_trailing_whitespace());
        assert_eq!(ws.text(), "a\nb\n\n\n");
        assert!(ws.trim_final_newlines());
        assert_eq!(ws.text(), "a\nb\n");
        let mut no_nl = EditorView::from_str("hello");
        assert!(no_nl.insert_final_newline());
        assert_eq!(no_nl.text(), "hello\n");
        assert!(!no_nl.insert_final_newline());
    }

    #[test]
    fn test_m4_2_true_multicursor_all_operations_and_box_selection() {
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Multi-cursor comments, indent/outdent, move_lines, duplicate_lines, delete_lines
        let mut v = EditorView::from_str("alpha\nbeta\ngamma\ndelta");
        v.cursor_state.selections = vec![
            Selection::cursor(Position::new(0, 2)),
            Selection::cursor(Position::new(2, 2)),
        ];
        assert!(v.toggle_line_comment());
        assert_eq!(v.text(), "// alpha\nbeta\n// gamma\ndelta");
        assert!(v.toggle_line_comment());
        assert_eq!(v.text(), "alpha\nbeta\ngamma\ndelta");

        // indent_lines indents line starts for all cursors; outdent_selection outdents all cursors
        assert!(v.indent_lines());
        assert_eq!(v.text(), "    alpha\nbeta\n    gamma\ndelta");
        v.outdent_selection();
        assert_eq!(v.text(), "alpha\nbeta\ngamma\ndelta");
        // indent_selection with collapsed cursors inserts indent at each cursor
        v.indent_selection();
        assert_eq!(v.text(), "al    pha\nbeta\nga    mma\ndelta");
        assert!(v.undo());
        assert_eq!(v.text(), "alpha\nbeta\ngamma\ndelta");

        assert!(v.duplicate_lines_down());
        assert_eq!(v.text(), "alpha\nalpha\nbeta\ngamma\ngamma\ndelta");
        assert!(v.delete_lines());
        assert_eq!(v.text(), "alpha\nbeta\ngamma\ndelta");

        // Multi-cursor move_lines_down (disjoint blocks move together)
        v.cursor_state.selections = vec![
            Selection::cursor(Position::new(0, 0)),
            Selection::cursor(Position::new(2, 0)),
        ];
        assert!(v.move_lines_down());
        assert_eq!(v.text(), "beta\nalpha\ndelta\ngamma");

        // 2. Multi-cursor copy, cut, and distributed multi-line paste
        let mut cp = EditorView::from_str("one\ntwo\nthree");
        cp.cursor_state.selections = vec![
            Selection::new(Position::new(0, 0), Position::new(0, 3)),
            Selection::new(Position::new(2, 0), Position::new(2, 5)),
        ];
        assert_eq!(cp.copy().as_deref(), Some("one\nthree"));
        assert_eq!(*cp.clipboard_buffer.lock(), "one\nthree");
        assert_eq!(cp.cut().as_deref(), Some("one\nthree"));
        assert_eq!(cp.text(), "\ntwo\n");
        // Distribute 2 lines across 2 cursors
        *cp.clipboard_buffer.lock() = "FIRST\nSECOND".to_string();
        assert!(cp.paste());
        assert_eq!(cp.text(), "FIRST\ntwo\nSECOND");

        // 3. Multi-cursor Enter & bracket auto-close + closing overtype
        let mut br = EditorView::from_str("a\nb");
        br.cursor_state.selections = vec![
            Selection::cursor(Position::new(0, 1)),
            Selection::cursor(Position::new(1, 1)),
        ];
        br.handle_char_input_with_brackets("(");
        assert_eq!(br.text(), "a()\nb()");
        br.handle_char_input_with_brackets("x");
        assert_eq!(br.text(), "a(x)\nb(x)");
        br.handle_char_input_with_brackets(")"); // overtype auto-closed ')'
        assert_eq!(br.text(), "a(x)\nb(x)");
        br.handle_enter_with_language_config();
        assert_eq!(br.text(), "a(x)\n\nb(x)\n");

        // 4. Ctrl+K Ctrl+D (skip & add next occurrence) + Shift+Alt+I (cursors at line ends)
        let mut occ = EditorView::from_str("foo bar foo baz foo");
        occ.is_focused = true;
        occ.set_primary_position(Position::new(0, 1));
        occ.add_selection_to_next_find_match(); // selects first "foo"
        occ.add_selection_to_next_find_match(); // adds second "foo"
        assert_eq!(occ.cursor_state.selections.len(), 2);
        // Ctrl+K Ctrl+D replaces the latest selection (second "foo") with third "foo"
        occ.move_selection_to_next_find_match();
        assert_eq!(occ.cursor_state.selections.len(), 2);
        assert_eq!(occ.cursor_state.selections[0].start(), Position::new(0, 0));
        assert_eq!(occ.cursor_state.selections[1].start(), Position::new(0, 16));

        let mut ends = EditorView::from_str("aa\nbbbb\nc");
        *ends.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(2, 1));
        assert!(ends.add_cursors_to_line_ends());
        assert_eq!(
            ends.cursor_state.selections,
            vec![
                Selection::cursor(Position::new(0, 2)),
                Selection::cursor(Position::new(1, 4)),
                Selection::cursor(Position::new(2, 1)),
            ]
        );

        // 5. Alt+Click adds cursor and Alt+Click on existing cursor removes it
        let mut ac = EditorView::from_str("line one\nline two\nline three");
        ac.is_focused = true;
        let mut scene = Scene::new();
        ac.render(bounds, &theme, &font, &mut scene);
        let gw = ac.gutter_width(&font);
        ac.set_primary_position(Position::new(0, 0));
        let alt_click_line2 = InputEvent::MouseDown(MouseEvent {
            position: Point::new(gw + 16.0, font.line_height * 1.5),
            button: MouseButton::Left,
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::none()
            },
            click_count: 1,
        });
        ac.handle_event(&alt_click_line2, bounds);
        assert_eq!(ac.cursor_state.selections.len(), 2);
        assert_eq!(ac.cursor_state.selections[1].active.line, 1);
        // Alt+Click exact same spot removes the added cursor
        ac.handle_event(&alt_click_line2, bounds);
        assert_eq!(ac.cursor_state.selections.len(), 1);

        // 6. Visual-column box selection (Ctrl+Shift+Alt+Arrows)
        let mut bx = EditorView::from_str("abcdef\n123456\nABCDEF");
        bx.set_primary_position(Position::new(0, 1));
        bx.column_select_down();
        bx.column_select_down();
        bx.column_select_right();
        bx.column_select_right();
        // Focus row (line 2) is primary cursor; lines 0..=2 all selected across columns 1..3
        assert_eq!(bx.cursor_state.selections.len(), 3);
        assert_eq!(
            bx.cursor_state.primary(),
            &Selection::new(Position::new(2, 1), Position::new(2, 3))
        );
        let mut sorted_box = bx.cursor_state.selections.clone();
        sorted_box.sort_by_key(|s| s.start().line);
        assert_eq!(
            sorted_box,
            vec![
                Selection::new(Position::new(0, 1), Position::new(0, 3)),
                Selection::new(Position::new(1, 1), Position::new(1, 3)),
                Selection::new(Position::new(2, 1), Position::new(2, 3)),
            ]
        );
    }

    #[test]
    fn test_m4_2_visual_decorations_and_render_modes() {
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 320.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Buffer with indent, blank line, tabs, spaces, control char (\x07 + ZWSP), repeated word "alpha"
        let src = "fn demo() {\n    let alpha = 1;  \n\n    \tlet y = alpha;\x07\u{200B}\n}\nline6\nline7\nline8\nline9\nline10\n";
        let mut view = EditorView::from_str(src);
        view.is_focused = true;
        view.set_primary_position(Position::new(1, 10)); // inside "alpha"

        // Configure Git gutter diff bars, Quick Fix lightbulb, rulers, DecorationModel, renderControlCharacters
        let mut git_lines = BTreeMap::new();
        git_lines.insert(0, GitGutterChangeKind::Added);
        git_lines.insert(1, GitGutterChangeKind::Modified);
        git_lines.insert(2, GitGutterChangeKind::Deleted);
        view.set_git_diff_lines(git_lines);
        view.set_quick_fix_actions(vec![EditorCodeActionIndicator {
            line: 1,
            title: "Extract constant".to_string(),
            is_preferred: true,
        }]);
        view.set_rulers(vec![40, 80]);
        view.set_render_control_characters(true);
        view.set_render_whitespace(RenderWhitespace::All);
        view.register_text_editor_decoration_type(TextEditorDecorationType::from_vscode_json(
            "m4_dec",
            &serde_json::json!({
                "backgroundColor": "#22884466",
                "overviewRulerColor": "#22cc66",
                "overviewRulerLane": 4
            }),
        ));
        view.decoration_model.set_type_decorations(
            "m4_dec",
            vec![EditorDecorationItem {
                range: Range::new(Position::new(0, 0), Position::new(0, 2)),
                hover_message: None,
                render_options_override: None,
            }],
        );
        view.add_line_decoration(LineDecoration {
            range: Range::new(Position::new(4, 0), Position::new(4, 1)),
            kind: DecorationKind::WarningSquiggle,
            message: Some("warn".to_string()),
        });

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Git gutter diff bars rendered with theme gutter diff colors
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.gutter_added_bg)));
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.gutter_modified_bg)));
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.gutter_deleted_bg)));

        // Overview ruler markers rendered for git diffs & typed DecorationModel
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.overview_ruler_added)));
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.overview_ruler_modified)));

        // Quick Fix lightbulb rendered & clickable in gutter
        assert!(scene.glyph_runs().iter().any(|r| r.text == "💡"));
        let gw = view.gutter_width(&font);
        let bulb_x = view.lightbulb_x(bounds, gw, 1);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(bulb_x + 4.0, font.line_height * 1.5),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.take_quick_fix_request(), Some(Position::new(1, 0)));
        assert_eq!(
            view.take_last_action(),
            Some(EditorAction::ExecuteCommand(
                "editor.action.quickFix".to_string()
            ))
        );

        // Vertical rulers rendered
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.ruler_fg)
                && (q.bounds.width() - 1.0).abs() < 0.01));

        // Occurrence highlights for "alpha" rendered
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_extra.word_highlight_bg)));

        // Whitespace glyphs ('·' and '→') and control char badges ('^G', 'U+200B') rendered
        assert!(scene.glyph_runs().iter().any(|r| r.text == "·"));
        assert!(scene.glyph_runs().iter().any(|r| r.text == "→"));
        assert!(scene.glyph_runs().iter().any(|r| r.text == "^G"));
        assert!(scene.glyph_runs().iter().any(|r| r.text == "U+200B"));

        // Verify all 5 renderWhitespace modes produce strictly expected dot counts
        let count_ws = |v: &mut EditorView, mode: RenderWhitespace| -> usize {
            v.set_render_whitespace(mode);
            let mut sc = Scene::new();
            v.render(bounds, &theme, &font, &mut sc);
            sc.glyph_runs()
                .iter()
                .filter(|r| r.text == "·" || r.text == "→")
                .count()
        };
        let mut ws_v = EditorView::from_str("  a b  c  "); // 2 lead + 1 single + 2 double + 2 trail = 7
        ws_v.set_primary_position(Position::new(0, 0));
        assert_eq!(count_ws(&mut ws_v, RenderWhitespace::None), 0);
        assert_eq!(count_ws(&mut ws_v, RenderWhitespace::Trailing), 2);
        assert_eq!(count_ws(&mut ws_v, RenderWhitespace::Boundary), 6); // skips single space between a & b
        assert_eq!(count_ws(&mut ws_v, RenderWhitespace::All), 7);
        *ws_v.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(0, 4)); // "  a " -> 3 spaces
        assert_eq!(count_ws(&mut ws_v, RenderWhitespace::Selection), 3);

        // Verify all 4 lineNumbers modes (On, Relative, Interval, Off)
        let mut ln_v = EditorView::from_str(src);
        ln_v.set_primary_position(Position::new(2, 0)); // line 3 (1-based)
        let gw_on = ln_v.gutter_width(&font);
        ln_v.set_line_numbers(LineNumbersMode::Relative);
        let mut sc_rel = Scene::new();
        ln_v.render(bounds, &theme, &font, &mut sc_rel);
        // Line 3 shows "3", line 1 shows distance "2", line 2 shows distance "1"
        assert!(sc_rel.glyph_runs().iter().any(|r| r.text == "3" && r.bounds.min_x() < gw_on));
        assert!(sc_rel.glyph_runs().iter().any(|r| r.text == "2" && r.bounds.min_x() < gw_on));

        ln_v.set_line_numbers(LineNumbersMode::Interval);
        let mut sc_int = Scene::new();
        ln_v.render(bounds, &theme, &font, &mut sc_int);
        let int_nums: Vec<&str> = sc_int
            .glyph_runs()
            .iter()
            .filter(|r| r.bounds.min_x() < gw_on && r.text.chars().all(|c| c.is_ascii_digit()))
            .map(|r| r.text.as_str())
            .collect();
        assert!(int_nums.contains(&"3")); // active line
        assert!(int_nums.contains(&"10")); // multiple of 10
        assert!(!int_nums.contains(&"5"));

        ln_v.set_line_numbers(LineNumbersMode::Off);
        assert!(ln_v.gutter_width(&font) < gw_on);
        let mut sc_off = Scene::new();
        ln_v.render(bounds, &theme, &font, &mut sc_off);
        assert!(!sc_off
            .glyph_runs()
            .iter()
            .any(|r| r.bounds.min_x() < ln_v.gutter_width(&font)
                && r.text.chars().all(|c| c.is_ascii_digit())));

        // Verify CursorStyle (Block, Underline, LineThin, BlockOutline, UnderlineThin)
        let mut cur_v = EditorView::from_str("hello");
        cur_v.is_focused = true;
        cur_v.set_cursor_style(CursorStyle::Block);
        let mut sc_blk = Scene::new();
        cur_v.render(bounds, &theme, &font, &mut sc_blk);
        assert!(sc_blk
            .quads()
            .iter()
            .any(|q| q.bounds.width() >= font.char_width - 0.5
                && (q.bounds.height() - font.line_height).abs() < 0.1
                && q.background.is_some_and(|c| (c.r - theme.editor_cursor.r).abs() < 0.01)));

        cur_v.set_cursor_style(CursorStyle::Underline);
        let mut sc_ul = Scene::new();
        cur_v.render(bounds, &theme, &font, &mut sc_ul);
        assert!(sc_ul
            .quads()
            .iter()
            .any(|q| (q.bounds.height() - 2.0).abs() < 0.01
                && q.bounds.width() >= font.char_width - 0.5
                && q.background == Some(theme.editor_cursor)));
    }

    #[test]
    fn test_m4_review_regressions_binary_save_eol_undo_overlap_large_undo_and_space() {
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 240.0);

        // 1. Binary / read-only EditorView rejects save_sync & save_async without touching disk
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_m4_reg_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let bin_path = tmp_dir.join("payload.bin");
        let raw_bin = b"\x7FELF\x00\x01\x02\x00RAW_BYTES".to_vec();
        std::fs::write(&bin_path, &raw_bin).unwrap();
        let fs = FileSystemService::new();

        let mut bin_view = EditorView::from_binary_bytes(raw_bin.clone(), Some(bin_path.clone()));
        assert!(matches!(
            bin_view.save_sync(&fs),
            Err(FileSystemError::Io(ref e)) if e.kind() == std::io::ErrorKind::PermissionDenied
        ));
        {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut fut = std::pin::pin!(bin_view.save_async(&fs));
            assert!(matches!(
                std::future::Future::poll(fut.as_mut(), &mut cx),
                std::task::Poll::Ready(Err(FileSystemError::Io(ref e)))
                    if e.kind() == std::io::ErrorKind::PermissionDenied
            ));
        }
        assert_eq!(std::fs::read(&bin_path).unwrap(), raw_bin);

        // Read-only text EditorView also rejects save_sync & save_async
        let ro_path = tmp_dir.join("readonly.txt");
        std::fs::write(&ro_path, "untouched").unwrap();
        let ro_doc = Arc::new(RwLock::new(TextDocument::new(
            "untouched",
            Some(ro_path.clone()),
            Some("plaintext"),
        )));
        let mut ro_view = EditorView::from_document(ro_doc);
        ro_view.set_read_only(true);
        assert!(matches!(
            ro_view.save_sync(&fs),
            Err(FileSystemError::Io(ref e)) if e.kind() == std::io::ErrorKind::PermissionDenied
        ));
        assert_eq!(std::fs::read_to_string(&ro_path).unwrap(), "untouched");

        // 2. set_end_of_line goes through UndoRedoStack: no undo corruption & accurate is_dirty
        // Repro A: edit then convert LF->CRLF then undo twice -> restores exact original text
        let mut eol_v = EditorView::from_str("line1\nline2\nline3");
        eol_v.set_primary_position(Position::new(2, 0));
        eol_v.insert_text("XYZ");
        assert_eq!(eol_v.text(), "line1\nline2\nXYZline3");
        assert!(eol_v.set_end_of_line(EndOfLine::Crlf));
        assert_eq!(eol_v.text(), "line1\r\nline2\r\nXYZline3");
        assert_eq!(eol_v.end_of_line(), EndOfLine::Crlf);
        assert!(eol_v.undo());
        assert_eq!(eol_v.text(), "line1\nline2\nXYZline3");
        assert_eq!(eol_v.end_of_line(), EndOfLine::Lf);
        assert!(eol_v.undo());
        assert_eq!(eol_v.text(), "line1\nline2\nline3");
        assert!(eol_v.redo());
        assert_eq!(eol_v.text(), "line1\nline2\nXYZline3");
        assert!(eol_v.redo());
        assert_eq!(eol_v.text(), "line1\r\nline2\r\nXYZline3");
        assert_eq!(eol_v.end_of_line(), EndOfLine::Crlf);

        // Repro B: clean LF TextDocument -> set_end_of_line(Crlf) -> type "a" -> undo keeps is_dirty = true;
        // second undo reverts LF->CRLF conversion and clears is_dirty = false.
        let doc = Arc::new(RwLock::new(TextDocument::new(
            "line1\nline2\n",
            None,
            Some("plaintext"),
        )));
        let mut doc_v = EditorView::from_document(Arc::clone(&doc));
        assert!(!doc_v.is_dirty());
        assert!(doc_v.set_end_of_line(EndOfLine::Crlf));
        assert!(doc_v.is_dirty());
        doc_v.insert_text("a");
        assert!(doc_v.is_dirty());
        assert!(doc_v.undo()); // undoes "a", CRLF conversion still unsaved
        assert!(doc_v.is_dirty());
        assert_eq!(doc_v.end_of_line(), EndOfLine::Crlf);
        assert!(doc_v.undo()); // undoes LF->CRLF conversion, back to exact saved LF state
        assert!(!doc_v.is_dirty());
        assert_eq!(doc_v.end_of_line(), EndOfLine::Lf);
        assert_eq!(doc_v.text(), "line1\nline2\n");

        // Single-line (no newlines) clean LF doc -> set_end_of_line(Crlf) -> edit -> undo keeps is_dirty = true
        let sl_doc = Arc::new(RwLock::new(TextDocument::new(
            "hello",
            None,
            Some("plaintext"),
        )));
        let mut sl_v = EditorView::from_document(Arc::clone(&sl_doc));
        assert!(sl_v.set_end_of_line(EndOfLine::Crlf));
        assert!(sl_v.is_dirty());
        sl_v.insert_text("!");
        assert!(sl_v.undo());
        assert!(sl_v.is_dirty());

        // 3. Overlapping multi-cursor transform_case & toggle_block_comment never corrupt text
        let mut tc_v = EditorView::from_str("helloWorld");
        tc_v.cursor_state.selections = vec![
            Selection::cursor(Position::new(0, 1)),
            Selection::cursor(Position::new(0, 4)),
        ];
        assert!(tc_v.transform_case(TransformCaseKind::Snake));
        assert_eq!(tc_v.text(), "hello_world");

        let mut bc_v = EditorView::from_str("let x = 1;");
        bc_v.custom_comment_config = Some(CommentConfig::line_and_block("//", "/*", "*/"));
        bc_v.cursor_state.selections = vec![
            Selection::cursor(Position::new(0, 0)), // resolves to whole line 0..10
            Selection::new(Position::new(0, 4), Position::new(0, 9)), // overlapping 4..9
        ];
        assert!(bc_v.toggle_block_comment());
        assert_eq!(bc_v.text(), "/* let x = 1; */");

        // 4. Large-file undo/redo skips fold recompute cleanly without deadlock
        let big_src = "fn f() {\n    let x = 1;\n}\n".repeat(100_000); // 300,000+ lines
        let mut big_v = EditorView::from_str(&big_src);
        assert!(big_v.is_large_file());
        assert!(big_v.folding_model.ranges().is_empty());
        big_v.set_primary_position(Position::new(0, 0));
        big_v.insert_text("// ");
        assert!(big_v.undo());
        assert!(big_v.folding_model.ranges().is_empty());
        assert!(big_v.redo());
        assert!(big_v.folding_model.ranges().is_empty());

        // 5. KeyCode::Space routes through handle_char_input_with_brackets: overtype, coalescing & snippets
        let mut sp_ov = EditorView::from_str("abcd");
        sp_ov.is_focused = true;
        sp_ov.set_overtype_mode(true);
        sp_ov.set_primary_position(Position::new(0, 1));
        let space_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Space,
            Modifiers::none(),
        ));
        sp_ov.handle_event(&space_ev, bounds);
        assert_eq!(sp_ov.text(), "a cd");

        // Space coalescing creates clean word/whitespace undo boundaries
        let mut sp_coal = EditorView::from_str("");
        sp_coal.is_focused = true;
        for ch in ['h', 'i'] {
            sp_coal.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Char(ch),
                    Modifiers::none(),
                )),
                bounds,
            );
        }
        sp_coal.handle_event(&space_ev, bounds);
        sp_coal.handle_event(&space_ev, bounds);
        for ch in ['o', 'k'] {
            sp_coal.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Char(ch),
                    Modifiers::none(),
                )),
                bounds,
            );
        }
        assert_eq!(sp_coal.text(), "hi  ok");
        assert!(sp_coal.undo());
        assert_eq!(sp_coal.text(), "hi  ");
        assert!(sp_coal.undo());
        assert_eq!(sp_coal.text(), "hi");
        assert!(sp_coal.undo());
        assert_eq!(sp_coal.text(), "");

        // Space inside active snippet tabstop mirrors across linked placeholders
        let mut sp_snip = EditorView::from_str("");
        sp_snip.is_focused = true;
        assert!(sp_snip.insert_snippet("${1:ab} = ${1:ab}", None));
        assert_eq!(sp_snip.text(), "ab = ab");
        // Move to end of active tabstop and press Space
        sp_snip.set_primary_position(Position::new(0, 2));
        sp_snip.handle_event(&space_ev, bounds);
        assert_eq!(sp_snip.text(), "ab  = ab ");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_sync_external_document_change_prevents_dirty_state_collision() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_sync_ext_doc_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let file = tmp_dir.join("sample.rs");
        std::fs::write(&file, "v1\n").unwrap();

        let fs = rustcode_platform::fs::FileSystemService::new();
        let doc = Arc::new(RwLock::new(TextDocument::open_sync(&fs, &file).unwrap()));
        let mut view = EditorView::from_str("");
        view.set_document(Arc::clone(&doc));

        // 1. Edit & save -> undo_stack state_id == 1, doc.saved_alternative_version_id == 1
        view.insert_text("// edit 1\n");
        assert!(view.is_dirty());
        doc.write().save_sync(&fs).unwrap();
        view.undo_stack.mark_saved();
        assert!(!view.is_dirty());

        // 2. External disk change reloaded via mark_edited() + revert_sync() -> saved_alt == 2
        std::fs::write(&file, "v2 from disk\n").unwrap();
        {
            let mut d = doc.write();
            d.mark_edited();
            d.revert_sync(&fs).unwrap();
        }
        view.sync_external_document_change();
        assert!(!view.is_dirty());
        assert!(!view.undo_stack.can_undo());

        // 3. Very next edit MUST mark the document dirty (state_id 3 != saved_alt 2)
        view.insert_text("// local unsaved\n");
        assert!(
            view.is_dirty(),
            "first edit after external reload must mark document dirty"
        );
        assert!(view.undo());
        assert!(
            !view.is_dirty(),
            "undoing back to reloaded state must clear dirty flag"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_p4_wire_snippets_autocomplete_choices_mirrors_and_variables() {
        use crate::completion::{CompletionItemExtras, CompletionTextEdit, ResolvedCompletionItem};
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyEvent, MouseEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let reg = GrammarRegistry::new();

        // 1. SnippetRegistry integrated into autocomplete + live SnippetSession + $TM_*/$WORKSPACE_* + choice dropdown
        let doc = Arc::new(RwLock::new(TextDocument::new(
            "    ",
            Some(std::path::PathBuf::from("/repo/src/order_handler.rs")),
            None,
        )));
        let mut view = EditorView::from_document(doc);
        view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        view.set_workspace_context(
            Some(std::path::PathBuf::from("/repo")),
            Some("demo-ws".to_string()),
        );
        let added = view
            .load_user_snippets_json(
                "rust",
                r#"{
                    "Handler Snippet": {
                        "prefix": "myhdl",
                        "body": [
                            "// ws:$WORKSPACE_NAME file:$TM_FILENAME_BASE idx:$CURSOR_INDEX mirror:${1/(.*)/${1:/upcase}/}",
                            "pub fn ${1:handle}(arg: ${2|i32,u64,String|}) {",
                            "    let _ = ${1};",
                            "    $0",
                            "}"
                        ],
                        "description": "Custom handler snippet"
                    }
                }"#,
            )
            .unwrap();
        assert_eq!(added, 1);

        // Type prefix "myhdl" at indented column 4 and invoke autocomplete
        view.set_primary_position(Position::new(0, 4));
        view.insert_text("myhdl");
        view.trigger_suggest(None);
        assert!(view.autocomplete.is_visible);
        assert_eq!(view.autocomplete.selected_item().unwrap().label, "myhdl");
        assert!(view.commit_autocomplete());
        assert!(view.snippet_session.is_some());

        let text_after_commit = view.text();
        assert!(text_after_commit.contains("ws:demo-ws file:order_handler idx:0 mirror:HANDLE"));
        assert!(text_after_commit.contains("\n    pub fn handle(arg: i32) {"));
        assert!(text_after_commit.contains("\n        let _ = handle;"));

        // Mirror sync across typing, Backspace, Delete, and Paste (with transformed mirror BEFORE primary!)
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('r'), Modifiers::none())),
            bounds,
        );
        assert!(view.text().contains("mirror:R"));
        assert!(view.text().contains("pub fn r(arg: i32)"));
        assert!(view.text().contains("let _ = r;"));

        view.set_clipboard_text("un_job");
        assert!(view.paste());
        assert!(view.text().contains("mirror:RUN_JOB"));
        assert!(view.text().contains("pub fn run_job(arg: i32)"));
        assert!(view.text().contains("let _ = run_job;"));

        // Backspace trims last char from primary & both mirrors
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        assert!(view.text().contains("mirror:RUN_JO"));
        assert!(view.text().contains("pub fn run_jo(arg: i32)"));

        // Move left 1 inside active tabstop and press Delete
        view.move_cursor_left(false);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none())),
            bounds,
        );
        assert!(view.text().contains("mirror:RUN_J"));
        assert!(view.text().contains("pub fn run_j(arg: i32)"));

        // Tab advances to $2 choice dropdown (`i32`, `u64`, `String`)
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        assert!(view
            .snippet_session
            .as_ref()
            .unwrap()
            .is_choice_dropdown_open());

        // Render shows live choice dropdown UI
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.glyph_runs().iter().any(|g| g.text == "String"));
        assert!(view.snippet_choice_bounds.lock().is_some());

        // ArrowDown x2 -> "String", Enter applies choice
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(view.text().contains("pub fn run_j(arg: String)"));

        // Shift+Tab retreats back to $1, Escape exits snippet session
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Tab,
                Modifiers {
                    shift: true,
                    ..Modifiers::none()
                },
            )),
            bounds,
        );
        assert_eq!(
            view.snippet_session
                .as_ref()
                .unwrap()
                .active_group_ref()
                .unwrap()
                .index,
            1
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(view.snippet_session.is_none());

        // 2. UTF-16-safe autocomplete + completionItem/resolve + additionalTextEdits + commitCharacters + quickSuggestions
        let mut ac_view = EditorView::from_str("let 🦀 = Hash");
        ac_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        ac_view.set_completion_resolve_hook(Arc::new(|item, _| {
            if item.label == "HashMap" {
                Some(ResolvedCompletionItem {
                    detail: Some("std::collections::HashMap".into()),
                    documentation: Some("Hash map".into()),
                    insert_text: None,
                    additional_text_edits: vec![CompletionTextEdit {
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                        new_text: "use std::collections::HashMap;\n".into(),
                    }],
                    commit_characters: vec![':'],
                })
            } else {
                None
            }
        }));
        ac_view.completion_provider = Some(Arc::new(|_, _, _| {
            vec![CompletionItem::new("HashMap").with_kind(CompletionItemKind::Struct)]
        }));
        // Cursor at end of "let 🦀 = Hash" (UTF-16 col = 4 + 2 + 3 + 4 = 13)
        ac_view.set_primary_position(Position::new(0, 13));
        ac_view.trigger_suggest(None);
        assert!(ac_view.autocomplete.is_visible);
        assert_eq!(ac_view.autocomplete.trigger_position, Position::new(0, 9));
        // Typing commit character `:` commits HashMap + applies auto-import + appends `:`
        ac_view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(':'), Modifiers::none())),
            bounds,
        );
        assert_eq!(
            ac_view.text(),
            "use std::collections::HashMap;\nlet 🦀 = HashMap:"
        );

        // Quick suggestions blocked inside comments/strings, enabled in code
        let mut qs_view = EditorView::from_str("// fn\n\"fn\"\nfn");
        qs_view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        qs_view.set_primary_position(Position::new(0, 5));
        assert!(!qs_view.maybe_trigger_quick_suggest());
        qs_view.set_primary_position(Position::new(1, 3));
        assert!(!qs_view.maybe_trigger_quick_suggest());
        qs_view.set_primary_position(Position::new(2, 2));
        assert!(qs_view.maybe_trigger_quick_suggest());
        assert!(qs_view.autocomplete.is_visible);

        // Mouse click on snippet choice dropdown
        let mut click_snip = EditorView::from_str("");
        assert!(click_snip.insert_snippet("let v: ${1|u8,u16,u32|} = 0;$0", None));
        let mut cs_scene = Scene::new();
        click_snip.render(bounds, &theme, &font, &mut cs_scene);
        let cbox = click_snip.snippet_choice_bounds.lock().unwrap();
        let click_row2 = Point::new(cbox.min_x() + 10.0, cbox.min_y() + 2.0 + 22.0 * 1.5);
        click_snip.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(click_row2, MouseButton::Left)),
            bounds,
        );
        assert_eq!(click_snip.text(), "let v: u16 = 0;");
        let _ = CompletionItemExtras::default();
    }

    #[test]
    fn test_p4_wire_full_language_configuration_runtime() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::KeyEvent;

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        let reg = GrammarRegistry::new();

        // 1. Extension-registered custom language config overrides built-in cleanly on set_language
        reg.register_language_config_from_json(
            "mycustom",
            r#"{
                "comments": { "lineComment": "--" },
                "brackets": [["{", "}"]],
                "colorizedBracketPairs": [["{", "}"]],
                "autoClosingPairs": [
                    { "open": "{", "close": "}", "notIn": ["string", "comment"] },
                    { "open": "\"", "close": "\"", "notIn": ["string", "comment"] }
                ],
                "autoCloseBefore": ";:.,=}])> \n\t",
                "indentationRules": {
                    "increaseIndentPattern": "^\\s*begin\\b",
                    "decreaseIndentPattern": "^\\s*end\\b"
                },
                "folding": {
                    "markers": {
                        "start": "^\\s*--\\s*REGION_START\\b",
                        "end": "^\\s*--\\s*REGION_END\\b"
                    }
                },
                "wordPattern": "[A-Za-z][A-Za-z0-9_-]*"
            }"#,
        )
        .unwrap();

        // Switching language updates language_config (Rust -> mycustom)
        let mut view = EditorView::from_str("let s = \"\";\n// comment \nfoo");
        view.set_language("rust", theme.clone(), &reg);
        assert_eq!(
            view.language_config.as_ref().unwrap().comments.line_comment.as_deref(),
            Some("//")
        );

        // notIn: typing `"` or `{` inside string or comment must NOT auto-close
        view.set_primary_position(Position::new(0, 9)); // inside ""
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('{'), Modifiers::none())),
            bounds,
        );
        assert_eq!(view.buffer.read().get_line_content(0).unwrap(), "let s = \"{\";");

        view.set_primary_position(Position::new(1, 11)); // inside `// comment `
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('"'), Modifiers::none())),
            bounds,
        );
        assert_eq!(view.buffer.read().get_line_content(1).unwrap(), "// comment \"");

        // autoCloseBefore: typing `(` right before `foo` must NOT auto-close
        view.set_primary_position(Position::new(2, 0));
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('('), Modifiers::none())),
            bounds,
        );
        assert_eq!(view.buffer.read().get_line_content(2).unwrap(), "(foo");

        // Fixed JSDoc/Rustdoc Enter rule (`/**|*/` -> `\n * \n` aligned)
        let mut doc_v = EditorView::from_str("    /***/");
        doc_v.set_language("rust", theme.clone(), &reg);
        doc_v.set_primary_position(Position::new(0, 7)); // between `/**` and `*/`
        doc_v.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(doc_v.text(), "    /**\n     * \n    */");

        // Switch to extension-registered `mycustom`: real-time decreaseIndentPattern on `end`
        let mut custom_v = EditorView::from_str("    begin\n        en\n-- REGION_START\n  x\n-- REGION_END\nmy-custom-token");
        custom_v.set_language("mycustom", theme.clone(), &reg);
        assert_eq!(
            custom_v.language_config.as_ref().unwrap().comments.line_comment.as_deref(),
            Some("--")
        );
        // Typing `d` finishes `end` -> triggers decreaseIndentPattern outdent from 8 spaces to 4
        custom_v.set_primary_position(Position::new(1, 10));
        custom_v.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('d'), Modifiers::none())),
            bounds,
        );
        assert_eq!(custom_v.buffer.read().get_line_content(1).unwrap(), "    end");

        // folding.markers regex detected region lines 2..=4
        assert!(custom_v
            .folding_model
            .ranges()
            .iter()
            .any(|r| r.start_line == 2 && r.end_line == 4));

        // wordPattern selects hyphenated word `my-custom-token` cleanly
        let (ws, we) = custom_v.word_range_at(Position::new(5, 4));
        assert_eq!(ws, Position::new(5, 0));
        assert_eq!(we, Position::new(5, 15));

        // Filename detection via set_language_for_path
        let mut df_v = EditorView::from_str("FROM rust:1.80\n");
        df_v.set_language_for_path(std::path::Path::new("docker/Dockerfile"), theme, &reg);
        assert_eq!(df_v.detected_language_id().as_deref(), Some("dockerfile"));
        assert_eq!(
            df_v.language_config.as_ref().unwrap().comments.line_comment.as_deref(),
            Some("#")
        );
    }

    #[test]
    fn test_p4_wire_word_wrap_cache_visual_navigation_and_horizontal_wheel() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyEvent, ScrollEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Cached VisualLayout: zero per-frame rebuilds across repeated renders
        let mut view = EditorView::from_str("    alpha bravo charlie delta echo foxtrot\nsecond line")
            .with_minimap(false)
            .with_word_wrap(WordWrapMode::WordWrapColumn)
            .with_word_wrap_column(18)
            .with_wrapping_indent(WrappingIndent::Same);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let rebuilds_after_first = view.visual_layout_rebuild_count();
        assert_eq!(rebuilds_after_first, 1);
        for _ in 0..10 {
            let mut s = Scene::new();
            view.render(bounds, &theme, &font, &mut s);
        }
        assert_eq!(
            view.visual_layout_rebuild_count(),
            rebuilds_after_first,
            "repeated renders must reuse cached VisualLayout with zero rebuilds"
        );

        // Changing WrappingIndent invalidates cache cleanly
        view.set_wrapping_indent(WrappingIndent::Indent);
        let mut s2 = Scene::new();
        view.render(bounds, &theme, &font, &mut s2);
        assert_eq!(view.visual_layout_rebuild_count(), rebuilds_after_first + 1);

        // 2. Visual-row Up / Down / Home / End + Shift selection on wrapped line
        view.set_wrapping_indent(WrappingIndent::None);
        view.set_primary_position(Position::new(0, 6));
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        // Moved down to visual row 1 STILL on logical buffer line 0!
        let after_down = view.primary_position();
        assert_eq!(after_down.line, 0);
        assert!(after_down.column > 10);

        // Visual Home jumps to visual row 1 start (still > 0), second Home jumps to logical first non-ws (col 4)
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Home, Modifiers::none())),
            bounds,
        );
        let vis_home = view.primary_position();
        assert_eq!(vis_home.line, 0);
        assert!(vis_home.column > 4 && vis_home.column < after_down.column);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Home, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.primary_position(), Position::new(0, 4));

        // Shift+Down selects across visual rows on line 0
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::ArrowDown,
                Modifiers {
                    shift: true,
                    ..Modifiers::none()
                },
            )),
            bounds,
        );
        assert!(!view.cursor_state.primary().is_empty());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 4));
        assert!(view.cursor_state.primary().end().column > 10);

        // Visual End on row 0 stops at visual row 0 end first, then logical line end on second press
        view.set_primary_position(Position::new(0, 4));
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::End, Modifiers::none())),
            bounds,
        );
        let vis_end = view.primary_position();
        assert_eq!(vis_end.line, 0);
        assert!(vis_end.column < 42);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::End, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.primary_position(), Position::new(0, 42));

        // 3. Horizontal wheel scrolling (`delta_x`, `Shift+Wheel`, and `handle_scroll_xy`)
        let long_unwrapped = "x".repeat(250);
        let mut hview = EditorView::from_str(&long_unwrapped).with_minimap(false);
        assert_eq!(hview.scroll_left, 0.0);
        hview.handle_scroll_xy(-80.0, 0.0, false, bounds);
        assert!(hview.scroll_left > 5.0);
        let left_after_dx = hview.scroll_left;

        // Shift+Wheel vertical delta scrolls horizontally
        let shift_wheel = InputEvent::ScrollWheel(ScrollEvent {
            position: Point::new(200.0, 100.0),
            delta_x: 0.0,
            delta_y: -40.0,
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::none()
            },
        });
        assert_eq!(hview.handle_event(&shift_wheel, bounds), EventResult::Consumed);
        assert!(hview.scroll_left > left_after_dx);
    }

    #[test]
    fn test_p4_wire_m4_4_widgets_find_folding_minimap_sticky_brackets_lsp() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyEvent, MouseMoveEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 500.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let reg = GrammarRegistry::new();

        // 1. Upgraded Find/Replace: Preserve Case (Alt+P), Find in Selection (Alt+L), Select All (Alt+Enter), History
        let mut fview = EditorView::from_str("Foo bar\nFOO baz\nfoo qux\nfoo outside");
        *fview.cursor_state.primary_mut() = Selection::new(Position::new(0, 0), Position::new(2, 7));
        fview.open_replace();
        // Type "foo" into Find
        for ch in "foo".chars() {
            fview.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        assert_eq!(fview.find_replace.matches.len(), 4);
        // Alt+L scopes to selection (lines 0..=2 -> 3 matches)
        fview.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('l'),
                Modifiers {
                    alt: true,
                    ..Modifiers::none()
                },
            )),
            bounds,
        );
        assert!(fview.find_replace.find_in_selection);
        assert_eq!(fview.find_replace.matches.len(), 3);
        // Alt+P enables Preserve Case; Tab to Replace, type "hello", Replace All
        fview.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('p'),
                Modifiers {
                    alt: true,
                    ..Modifiers::none()
                },
            )),
            bounds,
        );
        assert!(fview.find_replace.preserve_case);
        fview.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        for ch in "hello".chars() {
            fview.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        assert_eq!(fview.replace_all(), 3);
        assert_eq!(fview.text(), "Hello bar\nHELLO baz\nhello qux\nfoo outside");

        // Alt+Enter selects all matches as multi-cursors
        fview.find_replace.set_find_in_selection(false, None);
        fview.find_replace.query = "hello".to_string();
        fview.recompute_find_matches(false);
        fview.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Enter,
                Modifiers {
                    alt: true,
                    ..Modifiers::none()
                },
            )),
            bounds,
        );
        assert_eq!(fview.cursor_state.selections.len(), 3);

        // 2. Folding: LSP ranges, Fold Levels 1-7, Comments/Imports/Manual, Persistence round-trip
        let mut fold_v = EditorView::from_str(
            "use a;\nuse b;\nfn outer() {\n    if true {\n        let x = 1;\n    }\n}\n",
        );
        fold_v.set_lsp_folding_ranges(vec![
            LspFoldingRange {
                start_line: 0,
                start_character: None,
                end_line: 1,
                end_character: None,
                kind: Some("imports".to_string()),
                collapsed_text: None,
            },
            LspFoldingRange {
                start_line: 2,
                start_character: None,
                end_line: 6,
                end_character: None,
                kind: None,
                collapsed_text: None,
            },
            LspFoldingRange {
                start_line: 3,
                start_character: None,
                end_line: 5,
                end_character: None,
                kind: None,
                collapsed_text: None,
            },
        ]);
        assert_eq!(fold_v.fold_level(2), 1);
        assert!(fold_v.folding_model.is_collapsed(3));
        assert!(!fold_v.folding_model.is_collapsed(2));
        assert_eq!(fold_v.fold_all_imports(), 1);
        let saved_json = fold_v.fold_state_json().unwrap();
        fold_v.unfold_all();
        assert!(!fold_v.folding_model.has_collapsed());
        fold_v.restore_fold_state_json(&saved_json).unwrap();
        assert!(fold_v.folding_model.is_collapsed(0));
        assert!(fold_v.folding_model.is_collapsed(3));

        // 3. Minimap (`Characters`, `Left`, `Mouseover` autohide, `MARK:` headers) + Sticky Scroll LSP + Brackets
        let src = "// MARK: - Core\npub mod app {\n    pub fn run<'a>(x: &'a str) {\n        let y = (1 + [2]);\n        let z = y;\n    }\n}\n";
        let mut ui_v = EditorView::from_str(src);
        ui_v.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        ui_v.set_minimap_render_mode(MinimapRenderMode::Characters);
        ui_v.set_minimap_side(MinimapSide::Left);
        ui_v.set_minimap_autohide(MinimapAutohide::Mouseover);
        assert!(ui_v.minimap_rect(bounds).is_none()); // hidden until hover
        let gutter_w = ui_v.gutter_width(&font);
        // Hover over left minimap edge -> reveals minimap
        ui_v.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(bounds.min_x() + gutter_w + 10.0, 50.0),
            }),
            bounds,
        );
        assert!(ui_v.minimap_rect_with_gutter(bounds, gutter_w).is_some());

        // Sticky Scroll LSP DocumentSymbol hierarchy + hover + click
        ui_v.set_sticky_scroll_lsp_symbols(vec![StickyScrollSymbol::new(
            "app",
            StickyScrollSymbolKind::Module,
            1,
            6,
        )
        .with_children(vec![StickyScrollSymbol::new(
            "run",
            StickyScrollSymbolKind::Function,
            2,
            5,
        )])]);
        ui_v.scroll_top = 4.0;
        ui_v.set_primary_position(Position::new(3, 18)); // inside `(1 + [2])` after Rust `'a` lifetime
        let mut ui_scene = Scene::new();
        ui_v.render(bounds, &theme, &font, &mut ui_scene);
        assert!(ui_scene.glyph_runs().iter().any(|g| g.text.contains("Core")));
        assert!(ui_scene.glyph_runs().iter().any(|g| g.text.contains("pub fn run")));

        // 4. Non-overlapping Inlay Hints + above-line ViewZone CodeLens + SignatureHelp cycling + editable Peek View + Rename error
        let mut lsp_v = EditorView::from_str("let total = add(1, 2);\nlet next = total;\nlet third = next;");
        lsp_v.set_minimap_enabled(false);
        lsp_v.set_inlay_hints(vec![EditorInlayHint {
            position: Position::new(0, 9), // after `let total`
            label: ": i32".to_string(),
            is_type: true,
            padding_left: true,
            padding_right: true,
            tooltip: None,
            color_swatch: None,
        }]);
        lsp_v.set_code_lenses(vec![EditorCodeLens {
            line: 0,
            title: "Run Test".to_string(),
            command: Some("rust.runTest".to_string()),
            arguments: vec![],
        }]);
        let mut lsp_scene = Scene::new();
        lsp_v.render(bounds, &theme, &font, &mut lsp_scene);

        // Verify CodeLens sits above line 0 (`y < line0_y`) and Inlay Hint shifts `" = add(1, 2);"` right!
        let lsp_runs = lsp_scene.glyph_runs();
        let lens_run = lsp_runs
            .iter()
            .copied()
            .find(|g| g.text == "Run Test")
            .unwrap();
        let hint_run = lsp_runs
            .iter()
            .copied()
            .find(|g| g.text == ": i32")
            .unwrap();
        let tail_run = lsp_runs
            .iter()
            .copied()
            .find(|g| g.text.contains("= add(1, 2);"))
            .unwrap();
        assert!(lens_run.origin.y < hint_run.origin.y);
        assert!(
            tail_run.origin.x >= hint_run.bounds.max_x() - 1.0,
            "code after inlay hint must shift right with zero overlap: tail_x={} hint_max_x={}",
            tail_run.origin.x,
            hint_run.bounds.max_x()
        );

        // Hit-testing on shifted text after inlay hint maps cleanly back to UTF-16 column >= 9
        let hit_pos = lsp_v.point_to_buffer_pos(
            Point::new(tail_run.origin.x + 2.0 * font.char_width, hint_run.origin.y + 4.0),
            bounds,
            lsp_v.gutter_width(&font),
            &font,
            true,
        );
        assert_eq!(hit_pos.line, 0);
        assert!(hit_pos.column >= 10);

        // Signature Help overload cycling via ArrowDown / ArrowUp
        lsp_v.set_signature_help(
            Some((
                vec![
                    SignatureEntry {
                        label: "add(a: i32, b: i32)".into(),
                        documentation: None,
                        parameters: vec![],
                        active_parameter: None,
                    },
                    SignatureEntry {
                        label: "add(a: f64, b: f64)".into(),
                        documentation: None,
                        parameters: vec![],
                        active_parameter: None,
                    },
                ],
                0,
                0,
            )),
            Position::new(0, 16),
        );
        lsp_v.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        assert_eq!(lsp_v.signature_help.active_signature, 1);
        lsp_v.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        assert_eq!(lsp_v.signature_help.active_signature, 0);
        lsp_v.clear_signature_help();

        // Editable inline ViewZone Peek View shifts lines below anchor_line AND supports inline editing
        lsp_v.open_peek_view(
            PeekKind::Definitions,
            "add",
            0,
            vec![PeekLocationItem {
                uri: "file:///math.rs".into(),
                display_path: "math.rs:10:1".into(),
                range: Range::new(Position::new(10, 0), Position::new(10, 3)),
                preview_lines: vec![(10, "fn add(a: i32, b: i32) -> i32 { a + b }".into())],
                preview_match_line: 10,
            }],
        );
        let mut peek_scene = Scene::new();
        lsp_v.render(bounds, &theme, &font, &mut peek_scene);
        let line1_run = peek_scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text.contains("let next = total;"))
            .unwrap();
        let peek_rect = lsp_v.peek_view.last_bounds.lock().unwrap();
        assert!(
            line1_run.origin.y >= peek_rect.max_y() - 2.0,
            "line below Peek View anchor must shift below ViewZone: line1_y={} peek_max_y={}",
            line1_run.origin.y,
            peek_rect.max_y()
        );
        // Click into preview pane, type edit, and verify `take_peek_preview_edit`
        lsp_v.peek_view.set_preview_focused(true);
        lsp_v.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('!'), Modifiers::none())),
            bounds,
        );
        let edit = lsp_v.take_peek_preview_edit().unwrap();
        assert!(edit.full_preview_text.contains('!'));
        lsp_v.peek_view.close();

        // Inline Rename error banner
        lsp_v.start_rename(Position::new(0, 4), "total");
        lsp_v.set_rename_error(Some("Invalid identifier".into()));
        let mut ren_scene = Scene::new();
        lsp_v.render(bounds, &theme, &font, &mut ren_scene);
        assert!(ren_scene
            .glyph_runs()
            .iter()
            .any(|g| g.text.contains("Invalid identifier")));
    }

    #[test]
    fn test_p4_wire_large_file_300k_lines_zero_o_n_stalls() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let reg = GrammarRegistry::new();

        // > 22 MiB & 300,000+ lines synthetic Rust buffer
        let line = "pub fn compute_item(val: usize) -> usize { val.saturating_mul(3) + 1 }\n";
        let payload = line.repeat(320_000);
        assert!(payload.len() >= LARGE_FILE_OPTIMIZATION_BYTE_THRESHOLD);

        let mut view = EditorView::from_str(&payload).with_minimap(true);
        assert!(view.is_large_file());
        view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        view.set_minimap_render_mode(MinimapRenderMode::Characters);

        let target_line = 200_000;
        view.scroll_top = target_line as f32;
        view.set_primary_position(Position::new(target_line, 41)); // on `{`

        // 1. Bounded bracket match on 22+ MiB / 320k-line file
        let matched = view.matching_bracket_pair();
        assert_eq!(
            matched,
            Some((Position::new(target_line, 41), Position::new(target_line, 69)))
        );

        // 2. Virtualized render + minimap emits strictly O(viewport) glyph runs & zero extra rebuilds
        let mut scene1 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene1);
        let runs1 = scene1.glyph_runs().len();
        assert!(runs1 > 0 && runs1 < 4_000, "unexpected large-file glyph count: {runs1}");
        let rebuilds1 = view.visual_layout_rebuild_count();

        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        assert_eq!(view.visual_layout_rebuild_count(), rebuilds1);

        // 3. Mid-file keystroke edit + merge conflict refresh + re-render stays fast & bounded
        view.set_primary_position(Position::new(target_line, 43));
        let start = std::time::Instant::now();
        view.insert_text("/*ok*/");
        let edit_elapsed = start.elapsed();
        assert!(
            view.buffer
                .read()
                .get_line_content(target_line)
                .unwrap()
                .contains("/*ok*/")
        );
        let mut scene3 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene3);
        assert!(scene3.glyph_runs().len() < 4_000);
        // Generous debug-mode ceiling ensuring zero O(N) scan (O(N) on 22 MiB in debug takes > 1s)
        assert!(
            edit_elapsed.as_millis() < 500,
            "large-file keystroke edit took {:?}, suspected O(N) stall",
            edit_elapsed
        );
    }

    #[test]
    fn test_p4_review_utf8_eol_auto_close_no_panic() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::KeyEvent;

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);
        let reg = GrammarRegistry::new();
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();

        // Both WITH and WITHOUT syntax highlighter attached, typing auto-close chars at EOL
        // on lines containing multi-byte UTF-8 (4-byte emoji + 2-byte accented chars) must never panic.
        for attach_lang in [true, false] {
            let mut view = EditorView::from_str("let 🦀 = \nlet café = \n// 🦀 comment ");
            if attach_lang {
                view.set_language("rust", theme.clone(), &reg);
            } else {
                view.set_language_config(
                    crate::language_config::LanguageConfigurationRegistry::get_builtin("rust")
                        .cloned(),
                );
            }

            // Line 0: `let 🦀 = ` -> UTF-16 len = 4 + 2 + 3 = 9
            view.set_primary_position(Position::new(0, 9));
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('('), Modifiers::none())),
                bounds,
            );
            assert_eq!(view.buffer.read().get_line_content(0).unwrap(), "let 🦀 = ()");

            // Line 1: `let café = ` -> UTF-16 len = 11
            view.set_primary_position(Position::new(1, 11));
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('"'), Modifiers::none())),
                bounds,
            );
            assert_eq!(view.buffer.read().get_line_content(1).unwrap(), "let café = \"\"");

            // Line 2: `// 🦀 comment ` -> UTF-16 len = 3 + 2 + 9 = 14 (comment: must NOT auto-close `"`)
            view.set_primary_position(Position::new(2, 14));
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('"'), Modifiers::none())),
                bounds,
            );
            assert_eq!(
                view.buffer.read().get_line_content(2).unwrap(),
                "// 🦀 comment \""
            );
        }
    }

    #[test]
    fn test_p4_review_decrease_indent_cursor_in_indent_and_mixed_ws() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::KeyEvent;

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);
        let reg = GrammarRegistry::new();
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();

        // Repro 1: cursor inside leading whitespace `"    "` at col 2, typing `}` must NOT panic
        let mut v1 = EditorView::from_str("    ");
        v1.set_language("rust", theme.clone(), &reg);
        v1.set_primary_position(Position::new(0, 2));
        v1.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('}'), Modifiers::none())),
            bounds,
        );
        assert_eq!(v1.text(), "}  ");

        // Repro 2: mixed leading whitespace `"  \t"` at col 3, typing `}` must strip the trailing `\t`
        // (leaving `"  }"`), NOT the leading space (`" \t}"`)!
        let mut v2 = EditorView::from_str("  \t");
        v2.set_language("rust", theme.clone(), &reg);
        v2.set_primary_position(Position::new(0, 3));
        v2.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('}'), Modifiers::none())),
            bounds,
        );
        assert_eq!(v2.text(), "  }");

        // Additional: cursor at col 0 inside `"    "` does not panic or remove trailing spaces
        let mut v3 = EditorView::from_str("    ");
        v3.set_language("rust", theme, &reg);
        v3.set_primary_position(Position::new(0, 0));
        v3.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('}'), Modifiers::none())),
            bounds,
        );
        assert_eq!(v3.text(), "}    ");
    }

    #[test]
    fn test_p4_review_visual_layout_cache_fold_unfold_undo_redo_and_thresholds() {
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let reg = GrammarRegistry::new();

        // 1. Two collapsed folds (0..=3 and 4..=7): jump_to_position_and_unfold unfolds fold 0
        //    while fold 4 stays collapsed (`has_collapsed` stays `true`). Render must NOT use stale cache!
        let src = "fn alpha() {\n    let a1 = 1;\n    let a2 = 2;\n}\nfn beta() {\n    let b1 = 1;\n    let b2 = 2;\n}\n";
        let mut view = EditorView::from_str(src).with_minimap(false);
        view.set_language(
            "rust",
            rustcode_platform::theme::ThemeService::default_dark_theme(),
            &reg,
        );
        assert!(view.folding_model.fold(0));
        assert!(view.folding_model.fold(4));
        let mut s1 = Scene::new();
        view.render(bounds, &theme, &font, &mut s1);
        assert!(!s1.glyph_runs().iter().any(|g| g.text.contains("a2")));
        assert!(!s1.glyph_runs().iter().any(|g| g.text.contains("b2")));

        // Jump inside fold 0 -> fold 0 unfolds, fold 4 stays collapsed
        view.jump_to_position_and_unfold(Position::new(2, 4));
        assert!(!view.folding_model.is_collapsed(0));
        assert!(view.folding_model.is_collapsed(4));
        let mut s2 = Scene::new();
        view.render(bounds, &theme, &font, &mut s2);
        assert!(
            s2.glyph_runs().iter().any(|g| g.text.contains("a2")),
            "unfolded body must be visible immediately after jump_to_position_and_unfold"
        );
        assert!(!s2.glyph_runs().iter().any(|g| g.text.contains("b2")));

        // 2. Find Next into collapsed fold 4 while re-folding fold 0 -> fold 4 unfolds and renders immediately
        assert!(view.folding_model.fold(0));
        let mut s3 = Scene::new();
        view.render(bounds, &theme, &font, &mut s3);
        assert!(!s3.glyph_runs().iter().any(|g| g.text.contains("b2")));
        view.open_find();
        view.find_replace.query = "b2".to_string();
        view.recompute_find_matches(true);
        assert!(view.folding_model.is_collapsed(0));
        assert!(!view.folding_model.is_collapsed(4));
        let mut s4 = Scene::new();
        view.render(bounds, &theme, &font, &mut s4);
        assert!(
            s4.glyph_runs().iter().any(|g| g.text.contains("b2")),
            "unfolded body must be visible immediately after find jump"
        );

        // 3. Single-line edit deleting `{` on folded header 0 while fold 4 stays collapsed
        //    removes fold 0 on recompute; subsequent render must show `a2`!
        view.close_find();
        assert!(view.folding_model.fold(4));
        let mut s5 = Scene::new();
        view.render(bounds, &theme, &font, &mut s5);
        assert!(!s5.glyph_runs().iter().any(|g| g.text.contains("a2")));
        // Delete `{` at (0, 11..12)
        view.set_primary_position(Position::new(0, 12));
        view.delete_backwards();
        let mut s6 = Scene::new();
        view.render(bounds, &theme, &font, &mut s6);
        assert!(
            s6.glyph_runs().iter().any(|g| g.text.contains("a2")),
            "body must become visible when single-line edit removes its collapsed header"
        );

        // 4. Undo/Redo clears live SnippetSession and refreshes VisualLayout before clamping scroll_top
        let mut uv = EditorView::from_str("line0\nline1\nline2\nline3\nline4\n").with_minimap(false);
        uv.scroll_top = 2.0;
        let mut su1 = Scene::new();
        uv.render(bounds, &theme, &font, &mut su1);
        assert!(uv.insert_snippet("let ${1:x} = $1;", None));
        assert!(uv.snippet_session.is_some());
        assert!(uv.undo());
        assert!(uv.snippet_session.is_none(), "undo must clear active SnippetSession");
        assert!(uv.redo());
        assert!(uv.snippet_session.is_none(), "redo must clear active SnippetSession");

        // 5. Custom large_byte_threshold / large_line_threshold preserved across VisualLayout::update_line_range
        let mut pbuf = PieceTable::from_str("short line one\nshort line two\nshort line three");
        let fmodel = FoldingModel::new();
        let mut vlayout = VisualLayout::build_with_options(
            &pbuf,
            &fmodel,
            Some(8),
            WrappingIndent::None,
            4,
            64,
            10,
        );
        assert!(vlayout.total_rows() > 3);
        // Push buffer above custom 64-byte threshold (well below global 20 MiB threshold!)
        pbuf.insert(0, &"x".repeat(80));
        vlayout.update_line_range(&pbuf, &fmodel, 0, 1, 1);
        assert_eq!(
            vlayout.total_rows(),
            pbuf.line_count(),
            "update_line_range must honor custom large_byte_threshold and switch to identity layout"
        );
    }

    #[test]
    fn test_p4_review_gutter_click_respects_codelens_and_peek_view_zones() {
        use rustcode_platform::render::MouseEvent;

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Line 0 has a CodeLens AND an open PeekView anchored below line 0.
        // Line 1 is a foldable block (`fn target() {\n    let k = 1;\n}`).
        let src = "let anchor = target();\nfn target() {\n    let k = 1;\n}\nlet trailing = 0;\n";
        let mut view = EditorView::from_str(src).with_minimap(false);
        view.set_code_lenses(vec![EditorCodeLens {
            line: 0,
            title: "1 reference".into(),
            command: Some("ref.show".into()),
            arguments: vec![],
        }]);
        view.open_peek_view(
            PeekKind::Definitions,
            "target",
            0,
            vec![PeekLocationItem {
                uri: "file:///t.rs".into(),
                display_path: "t.rs:1:1".into(),
                range: Range::new(Position::new(1, 0), Position::new(1, 6)),
                preview_lines: vec![(1, "fn target() {}".into())],
                preview_match_line: 1,
            }],
        );

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let line1_y = scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text.contains("fn target"))
            .unwrap()
            .origin
            .y;
        let peek_rect = view.peek_view.last_bounds.lock().unwrap();
        assert!(line1_y >= peek_rect.max_y() - 2.0);

        let gutter_w = view.gutter_width(&font);
        // Click fold chevron in gutter at line 1's ACTUAL rendered Y (shifted below CodeLens + PeekView)
        let fold_pt = Point::new(bounds.min_x() + gutter_w - 8.0, line1_y + font.line_height * 0.5);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(fold_pt, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::FoldToggled {
                line: 1,
                collapsed: true
            }),
            "gutter fold click below PeekView+CodeLens must target line 1"
        );
        assert!(view.folding_model.is_collapsed(1));

        // Click breakpoint margin in gutter at line 1's rendered Y -> toggles 1-based line 2
        let bp_pt = Point::new(bounds.min_x() + 6.0, line1_y + font.line_height * 0.5);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(bp_pt, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            view.last_gutter_action,
            Some(EditorGutterAction::BreakpointToggled {
                line: 2,
                added: true
            }),
            "gutter breakpoint click below PeekView+CodeLens must target line 2 (1-based)"
        );
    }

    #[test]
    fn test_p4_review_left_minimap_sticky_scroll_hover_and_choice_dropdown_window() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyEvent, MouseEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 500.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. MinimapSide::Left aligns Sticky Scroll code & LSP Hover past left minimap (`code_min_x`)
        let mut src = String::from("pub fn outer_scope() {\n");
        for i in 0..30 {
            src.push_str(&format!("    let item_{i} = {i};\n"));
        }
        src.push_str("}\n");
        let mut view = EditorView::from_str(&src);
        view.set_minimap_side(MinimapSide::Left);
        view.set_sticky_scroll_lsp_symbols(vec![StickyScrollSymbol::new(
            "outer_scope",
            StickyScrollSymbolKind::Function,
            0,
            31,
        )]);
        view.scroll_top = 10.0;
        view.set_lsp_hover(
            Some(LspHoverInfo {
                contents: "**Hover Doc**".into(),
                range: Some(Range::new(Position::new(12, 4), Position::new(12, 10))),
                position: Position::new(12, 4),
            }),
            None,
        );

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let gutter_w = view.gutter_width(&font);
        let (code_min_x, _) = view.code_horizontal_span(bounds, gutter_w);
        assert!(code_min_x > bounds.min_x() + gutter_w + 20.0);

        let sticky_run = scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text.contains("pub fn outer_scope"))
            .unwrap();
        assert!(
            sticky_run.origin.x >= code_min_x,
            "sticky scroll code must start at/after code_min_x ({code_min_x}), got {}",
            sticky_run.origin.x
        );
        let hover_rect = view.hover_surface.lock().last_bounds.unwrap();
        assert!(
            hover_rect.min_x() >= code_min_x,
            "LSP hover must align past left minimap ({code_min_x}), got {}",
            hover_rect.min_x()
        );

        // 2. Snippet choice dropdown with > 8 items windows around `selected` and maps clicks accurately
        let mut cv = EditorView::from_str("").with_minimap(false);
        assert!(cv.insert_snippet(
            "let v = ${1|c0,c1,c2,c3,c4,c5,c6,c7,c8,c9,c10,c11|};$0",
            None
        ));
        // ArrowDown 10 times -> selects `c10` (index 10, outside 0..8!)
        for _ in 0..10 {
            cv.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
                bounds,
            );
        }
        let mut cscene = Scene::new();
        cv.render(bounds, &theme, &font, &mut cscene);
        let runs = cscene.glyph_runs();
        assert!(
            runs.iter().any(|g| g.text == "c10"),
            "selected choice c10 must be visible in windowed dropdown"
        );
        assert!(
            runs.iter().any(|g| g.text == "c11") || runs.iter().any(|g| g.text == "c9"),
            "neighbor choices around c10 must be visible in windowed dropdown"
        );
        assert!(
            !runs.iter().any(|g| g.text == "c0"),
            "scrolled-out choice c0 must not occupy the 8-row window"
        );
        // Move to c11 (index 11 -> window is 4..12, so row 7 is c11) and click row 6 (`c10`)!
        cv.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        let mut cscene2 = Scene::new();
        cv.render(bounds, &theme, &font, &mut cscene2);
        let cbox = cv.snippet_choice_bounds.lock().unwrap();
        let click_row6 = Point::new(cbox.min_x() + 10.0, cbox.min_y() + 2.0 + 22.0 * 6.5);
        cv.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(click_row6, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            cv.text(),
            "let v = c10;",
            "clicking windowed row 6 (win_start=4) must pick c10, not c6"
        );
    }

    #[test]
    fn test_long_rs_2000_line_render_performance() {
        let long_rs: String = (0..2000)
            .map(|i| format!("fn item_{i}() -> usize {{ {i} }}\n"))
            .collect();
        let mut view = EditorView::from_str(&long_rs).with_minimap(true);
        let registry = GrammarRegistry::new();
        let theme_obj = rustcode_platform::theme::ThemeService::default_dark_theme();
        view.set_language("rust", theme_obj.clone(), &registry);

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::from_theme(&theme_obj);
        #[cfg(feature = "desktop")]
        let font = FontMetrics::default_monospace()
            .with_measurer(rustcode_platform::render::desktop_text_measurer());
        #[cfg(not(feature = "desktop"))]
        let font = FontMetrics::default_monospace();

        // Warm-up frame (populates syntax + max_line_width + text shaping caches)
        let mut warm_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut warm_scene);
        assert!(!warm_scene.glyph_runs().is_empty());
        let rebuilds_after_warmup = view.visual_layout_rebuild_count();

        // Repeated steady-state renders MUST NOT thrash text shaping or rebuild layout
        let steady_start = Instant::now();
        for _ in 0..5 {
            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);
            assert!(!scene.glyph_runs().is_empty());
        }
        let steady_avg_ms = steady_start.elapsed().as_secs_f64() * 1000.0 / 5.0;
        assert!(
            steady_avg_ms < 100.0,
            "2,000-line steady render regressed: avg {steady_avg_ms:.2} ms/frame (expected < 100 ms in debug)"
        );
        assert_eq!(
            view.visual_layout_rebuild_count(),
            rebuilds_after_warmup,
            "steady frames must not rebuild VisualLayout"
        );

        // Scrolling frames across new lines must remain well below interactive budget
        for step in 1..=4 {
            view.scroll_top = (step * 10) as f32;
            let scroll_start = Instant::now();
            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);
            let scroll_ms = scroll_start.elapsed().as_secs_f64() * 1000.0;
            assert!(!scene.glyph_runs().is_empty());
            assert!(
                scroll_ms < 250.0,
                "2,000-line scroll frame {step} took {scroll_ms:.2} ms (expected < 250 ms in debug)"
            );
        }

        // Editing the buffer to add a wide line at line 1500 must invalidate max_line_width_cache
        let gutter_w = view.gutter_width(&font);
        assert!(view.horizontal_scrollbar_rect(bounds, gutter_w, &font).is_none());
        let wide_comment = format!("// {}\n", "W".repeat(240));
        {
            let mut buf = view.buffer.write();
            let off = buf.position_to_offset(1500, 0);
            buf.insert(off, &wide_comment);
        }
        assert!(
            view.horizontal_scrollbar_rect(bounds, gutter_w, &font).is_some(),
            "horizontal scrollbar must appear immediately after inserting a 240-col line"
        );
        let max_sl = view.max_scroll_left(bounds, gutter_w, &font);
        assert!(
            max_sl > 50.0,
            "max_scroll_left should reflect the newly inserted wide line, got {max_sl}"
        );
    }

    #[test]
    fn test_max_line_width_cache_invalidates_on_inplace_piece_table_replacement() {
        let initial = format!("{}\n{}", "a".repeat(105), "b".repeat(105));
        let replaced = format!("{}\n{}", "a".repeat(200), "b".repeat(10));
        assert_eq!(initial.len(), replaced.len());

        let view = EditorView::from_str(&initial).with_minimap(false);
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 400.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let gutter_w = view.gutter_width(&font);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let before_sl = view.max_scroll_left(bounds, gutter_w, &font);
        assert_eq!(
            before_sl, 0.0,
            "105-char lines should fit inside 1000px viewport without horizontal scroll"
        );
        assert!(view.horizontal_scrollbar_rect(bounds, gutter_w, &font).is_none());

        // Replace the PieceTable in place with identical byte length & line count (without bumping EditorView epoch)
        *view.buffer.write() = PieceTable::from_str(&replaced);

        let after_sl = view.max_scroll_left(bounds, gutter_w, &font);
        assert!(
            after_sl > 50.0,
            "in-place PieceTable::from_str replacement with same len/lines must invalidate max_line_width_cache, got {after_sl}"
        );
        assert!(
            view.horizontal_scrollbar_rect(bounds, gutter_w, &font).is_some(),
            "horizontal scrollbar must appear immediately after in-place PieceTable replacement"
        );
    }

    #[test]
    fn selection_anchor_decoration_hover_and_escape_order() {
        let mut view = EditorView::from_str("alpha beta gamma\nsecond line\n").with_minimap(false);
        view.is_focused = true;
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let gutter_w = view.gutter_width(&font);

        // 1. Before setting an anchor, no anchor quads or hover exist.
        assert!(view.selection_anchor_screen_rect(bounds, gutter_w, &font).is_none());
        let mut scene_before = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_before);
        assert!(
            !scene_before
                .quads()
                .iter()
                .any(|q| q.background == Some(theme.focus_border) && (q.bounds.width() - 2.0).abs() < 0.1),
            "no selection anchor bar quad expected when anchor is unset"
        );

        // 2. Setting an anchor paints both the selection-colored cell and the 2px anchor bar.
        view.set_primary_position(Position::new(0, 6));
        assert_eq!(view.set_selection_anchor(), Position::new(0, 6));
        let anchor_rect = view
            .selection_anchor_screen_rect(bounds, gutter_w, &font)
            .expect("anchor rect must be visible");
        let mut scene_set = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_set);
        assert!(
            scene_set.quads().iter().any(|q| {
                q.background == Some(theme.editor_selection)
                    && (q.bounds.min_x() - anchor_rect.min_x()).abs() < 0.5
                    && (q.bounds.min_y() - anchor_rect.min_y()).abs() < 0.5
            }),
            "expected selection-anchor background cell quad at anchor position"
        );
        assert!(
            scene_set.quads().iter().any(|q| {
                q.background == Some(theme.focus_border)
                    && (q.bounds.min_x() - anchor_rect.min_x()).abs() < 0.5
                    && (q.bounds.width() - 2.0).abs() < 0.1
            }),
            "expected 2px selection-anchor indicator bar quad at anchor position"
        );

        // 3. Hovering over the anchor cell shows the "Selection Anchor" tooltip.
        let hover_pt = Point::new(
            anchor_rect.min_x() + anchor_rect.width() * 0.5,
            anchor_rect.min_y() + anchor_rect.height() * 0.5,
        );
        let move_on = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: hover_pt,
        });
        assert_eq!(view.handle_event(&move_on, bounds), EventResult::Consumed);
        assert!(view.hovered_selection_anchor);
        let mut scene_hover = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_hover);
        assert!(
            scene_hover
                .glyph_runs()
                .iter()
                .any(|r| r.text == "Selection Anchor"),
            "expected Selection Anchor hover tooltip text"
        );

        // Moving away clears the hover tooltip.
        let move_off = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: Point::new(anchor_rect.min_x() + 200.0, anchor_rect.min_y() + 100.0),
        });
        assert_eq!(view.handle_event(&move_off, bounds), EventResult::Consumed);
        assert!(!view.hovered_selection_anchor);
        let mut scene_hover_off = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_hover_off);
        assert!(
            !scene_hover_off
                .glyph_runs()
                .iter()
                .any(|r| r.text == "Selection Anchor")
        );

        // 4. Escape order: cancels selection anchor FIRST while keeping multiple cursors;
        //    second Escape clears secondary cursors.
        view.cursor_state
            .add_selection(Selection::cursor(Position::new(1, 3)));
        assert_eq!(view.cursor_state.selections.len(), 2);
        assert!(view.has_selection_anchor());
        let esc = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Escape,
            Modifiers::none(),
        ));
        assert_eq!(view.handle_event(&esc, bounds), EventResult::Consumed);
        assert!(!view.has_selection_anchor(), "first Escape must cancel anchor");
        assert_eq!(
            view.cursor_state.selections.len(),
            2,
            "first Escape must preserve secondary cursors"
        );
        // Anchor decoration disappears after cancelling.
        let mut scene_cleared = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_cleared);
        assert!(
            !scene_cleared
                .quads()
                .iter()
                .any(|q| q.background == Some(theme.focus_border) && (q.bounds.width() - 2.0).abs() < 0.1),
            "selection anchor bar must disappear once cancelled"
        );
        // Second Escape removes secondary cursors.
        assert_eq!(view.handle_event(&esc, bounds), EventResult::Consumed);
        assert_eq!(view.cursor_state.selections.len(), 1);

        // 5. select_from_anchor_to_cursor clears the anchor, so the first Escape collapses selection.
        view.set_primary_position(Position::new(0, 6));
        view.set_selection_anchor();
        view.set_primary_position(Position::new(0, 10));
        assert!(view.select_from_anchor_to_cursor());
        assert!(!view.has_selection_anchor());
        assert!(!view.cursor_state.primary().is_empty());
        assert_eq!(view.handle_event(&esc, bounds), EventResult::Consumed);
        assert!(
            view.cursor_state.primary().is_empty(),
            "first Escape after select_from_anchor_to_cursor must collapse selection"
        );
        assert_eq!(view.primary_position(), Position::new(0, 10));
    }

    #[test]
    fn multi_cursor_modifier_ctrl_and_column_selection_mode_change_the_gestures() {
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut view = EditorView::from_str("line one\nline two\nline three");
        view.is_focused = true;
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let gw = view.gutter_width(&font);
        let at = Point::new(gw + 16.0, font.line_height * 1.5);
        let click = |modifiers: Modifiers| {
            InputEvent::MouseDown(MouseEvent {
                position: at,
                button: MouseButton::Left,
                modifiers,
                click_count: 1,
            })
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };

        // `editor.multiCursorModifier: ctrlCmd`: Ctrl+Click adds a cursor, Alt+Click goes to
        // the definition.
        view.set_multi_cursor_modifier_ctrl(true);
        view.set_primary_position(Position::new(0, 0));
        view.last_action = None;
        view.handle_event(&click(ctrl), bounds);
        assert_eq!(view.cursor_state.selections.len(), 2);
        assert!(!matches!(view.last_action, Some(EditorAction::GoToDefinition(_))));
        view.handle_event(&click(alt), bounds);
        assert_eq!(view.cursor_state.selections.len(), 1);
        assert!(matches!(view.last_action, Some(EditorAction::GoToDefinition(_))));

        // Column Selection Mode: a plain drag makes a box selection and Shift+Down extends
        // it as a column.
        view.set_multi_cursor_modifier_ctrl(false);
        view.set_column_selection(true);
        view.handle_event(&click(Modifiers::none()), bounds);
        assert!(matches!(view.drag_mode, DragSelectionMode::Column(_)));
        view.handle_event(
            &InputEvent::MouseUp(MouseEvent::new(at, MouseButton::Left)),
            bounds,
        );
        let shift_down = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::ArrowDown,
            Modifiers {
                shift: true,
                ..Modifiers::none()
            },
        ));
        view.handle_event(&shift_down, bounds);
        assert_eq!(view.cursor_state.selections.len(), 2);

        view.set_column_selection(false);
        view.cursor_state.clear_secondary_cursors();
        view.set_primary_position(Position::new(0, 0));
        view.handle_event(&shift_down, bounds);
        assert_eq!(view.cursor_state.selections.len(), 1);
    }
}

/// Hand-test note C3: in a 1.2 MB single-line file every cursor move re-read, re-copied and
/// re-shaped the whole line, and `End` left the view at the start of the line.
#[cfg(test)]
mod long_line_tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        HeadlessTextMeasurer, KeyEvent, SharedTextMeasurer, TextMeasureSpec, TextMeasurer,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts the bytes handed to text measurement, like a desktop measurer that shapes them.
    #[derive(Debug, Default)]
    struct CountingMeasurer {
        bytes: Arc<AtomicUsize>,
    }

    impl TextMeasurer for CountingMeasurer {
        fn measure_text(&self, text: &str, font: &FontMetrics, spec: &TextMeasureSpec<'_>) -> f32 {
            self.bytes.fetch_add(text.len(), Ordering::Relaxed);
            HeadlessTextMeasurer.measure_text(text, font, spec)
        }
        fn measure_line_prefix_width(
            &self,
            line: &str,
            byte_end: usize,
            font: &FontMetrics,
            tab_size: usize,
        ) -> f32 {
            self.bytes.fetch_add(line.len(), Ordering::Relaxed);
            HeadlessTextMeasurer.measure_line_prefix_width(line, byte_end, font, tab_size)
        }
        fn measure_line_full_width(&self, line: &str, font: &FontMetrics, tab_size: usize) -> f32 {
            self.bytes.fetch_add(line.len(), Ordering::Relaxed);
            HeadlessTextMeasurer.measure_line_full_width(line, font, tab_size)
        }
        fn hit_test_line_utf16(
            &self,
            line: &str,
            rel_x: f32,
            font: &FontMetrics,
            tab_size: usize,
            round: bool,
        ) -> usize {
            self.bytes.fetch_add(line.len(), Ordering::Relaxed);
            HeadlessTextMeasurer.hit_test_line_utf16(line, rel_x, font, tab_size, round)
        }
    }

    fn key(view: &mut EditorView, code: KeyCode, bounds: Rect) {
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(code, Modifiers::none())),
            bounds,
        );
    }

    #[test]
    fn cursor_moves_in_a_megabyte_line_are_cheap_and_the_view_follows() {
        let mut text = String::from("[");
        let mut i = 0;
        let c3n: usize = 1_200_000;
        while text.len() < c3n {
            text.push_str(&format!("{{\"id\":{i},\"tags\":[\"a\",\"b\"]}},"));
            i += 1;
        }
        text.push_str("{}]");
        let line_len = text.len();
        let mut view = EditorView::from_str(&text);
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        let styles = WorkbenchThemeStyles::from_theme(&theme);
        let measured = Arc::new(AtomicUsize::new(0));
        let font = FontMetrics::default_monospace().with_measurer(SharedTextMeasurer::new(
            CountingMeasurer {
                bytes: Arc::clone(&measured),
            },
        ));
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        view.render(bounds, &styles, &font, &mut Scene::new());

        let started = Instant::now();
        measured.store(0, Ordering::Relaxed);
        key(&mut view, KeyCode::End, bounds);
        view.render(bounds, &styles, &font, &mut Scene::new());
        assert_eq!(view.primary_position().column, line_len);
        // The caret is drawn inside the text area: the view scrolled to the end.
        let caret = view.primary_cursor_rect(bounds, &font).unwrap();
        let (code_min_x, code_max_x) = view.code_horizontal_span(bounds, view.gutter_width(&font));
        assert!(
            view.scroll_left > c3n as f32 * 0.8,
            "scroll_left {}",
            view.scroll_left
        );
        assert!(
            caret.min_x() > code_min_x && caret.max_x() <= code_max_x,
            "caret {caret:?} outside {code_min_x}..{code_max_x}"
        );

        for _ in 0..20 {
            key(&mut view, KeyCode::ArrowLeft, bounds);
            view.render(bounds, &styles, &font, &mut Scene::new());
        }
        for _ in 0..5 {
            key(&mut view, KeyCode::ArrowRight, bounds);
            view.render(bounds, &styles, &font, &mut Scene::new());
        }
        assert_eq!(view.primary_position().column, line_len - 15);
        // Work per move no longer grows with the line: each move and frame measures at most a
        // few times the 10,000 bytes that are shaped exactly, not the 1.2 MB line.
        let per_step = measured.load(Ordering::Relaxed) / 26;
        assert!(
            per_step < 200_000,
            "measured {per_step} bytes per cursor move"
        );
        key(&mut view, KeyCode::Home, bounds);
        assert_eq!(view.scroll_left, 0.0);
        // Generous: was minutes in a debug build, now well under a second per move.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "{:?}",
            started.elapsed()
        );
    }

    /// Iteration 2 note E10: the line Go to Line previews is drawn highlighted, also while
    /// the editor does not have focus.
    #[test]
    fn range_highlight_draws_whole_lines() {
        let text: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let mut view = EditorView::from_str(&text);
        view.is_focused = false;
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        let styles = WorkbenchThemeStyles::from_theme(&theme);
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let bg = styles.editor_extra.range_highlight_bg;
        let count = |view: &mut EditorView| {
            let mut scene = Scene::new();
            view.render(bounds, &styles, &font, &mut scene);
            scene
                .quads()
                .iter()
                .filter(|q| q.background == Some(bg))
                .map(|q| q.bounds)
                .collect::<Vec<_>>()
        };
        assert!(count(&mut view).is_empty());
        view.range_highlight = Some((3, 4));
        let quads = count(&mut view);
        assert_eq!(quads.len(), 2);
        assert!((quads[0].min_y() - 3.0 * font.line_height).abs() < 0.5);
        assert!(quads[0].width() > 600.0);
    }

    #[test]
    fn keyboard_moves_keep_the_cursor_in_view() {
        let text: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let mut view = EditorView::from_str(&text);
        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        let styles = WorkbenchThemeStyles::from_theme(&theme);
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        view.render(bounds, &styles, &font, &mut Scene::new());
        for _ in 0..100 {
            key(&mut view, KeyCode::ArrowDown, bounds);
        }
        let rows = bounds.height() / font.line_height;
        assert!(
            view.scroll_top > 100.0 - rows && view.scroll_top <= 100.0,
            "{}",
            view.scroll_top
        );
        // Scrolling away with the wheel does not move the view back until the cursor moves.
        view.scroll_top = 0.0;
        key(&mut view, KeyCode::Escape, bounds);
        assert_eq!(view.scroll_top, 0.0);
        key(&mut view, KeyCode::ArrowUp, bounds);
        assert!(view.scroll_top > 90.0 - rows);
    }
}
