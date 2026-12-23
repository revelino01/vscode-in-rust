//! `rustcode-editor` — Layer 2: Text Editing Engine.
//!
//! Provides the core text buffer backed by a high-performance Piece Table,
//! transactional undo/redo history, and cursor/selection management.

pub mod completion;
pub mod cursor;
pub mod diff;
pub mod document;
pub mod find_replace;
pub mod folding;
pub mod language_config;
pub mod merge;
pub mod model;
pub mod snippets;
pub mod syntax;
pub mod view;
pub mod viewmodel;

pub const LARGE_FILE_BYTE_THRESHOLD: usize = 20 * 1024 * 1024;
pub const LARGE_FILE_LINE_THRESHOLD: usize = 300_000;

pub use completion::{
    expand_snippet, fuzzy_match, should_trigger_quick_suggest, AutocompleteWidget, CompletionItem,
    CompletionItemExtras, CompletionItemKind, CompletionList, CompletionResolveHook,
    CompletionTextEdit, QuickSuggestionsConfig, ResolvedCompletionItem,
};
pub use cursor::{CursorState, Position, Range, RangeEdit, Selection};
pub use diff::{
    compute_full_diff, compute_hidden_regions, compute_line_diff, compute_line_hunks,
    compute_word_diff, detect_moved_blocks, myers_diff, myers_linear_hunks, split_diff_lines,
    DiffCell, DiffChange, DiffEditorView, DiffHunkAction, DiffModel, DiffOpKind, DiffPane,
    DiffViewMode, EditOp, FullDiffResult, HiddenRegion, HunkStagePatch, InlineDiffRow, LineHunk,
    LineWordDiff, MovedBlock, SideBySideDiffRow, WordSpan,
};
pub use document::{
    AutoSaveConfig, AutoSaveMode, AutoSaveService, EndOfLine, TextDocument, TextEncoding,
    UnencodableText,
};
pub use find_replace::{
    FindInputState, FindMatch, FindMatchMarker, FindReplaceAction, FindReplaceClickTarget,
    FindReplaceFocus, FindReplaceKeyOutcome, FindReplaceLayout, FindReplaceWidget,
};
pub use folding::{
    FoldingMarkers, FoldingModel, FoldingPersistenceState, FoldingRange, FoldingRangeKind,
    LspFoldingRange,
};
pub use language_config::{
    AutoClosingPair, CommentRule, EnterActionSpec, EnterIndentKind, IndentationRule,
    LanguageConfiguration, LanguageConfigurationRegistry, OnEnterRule,
};
pub use merge::{
    apply_merge_resolutions, parse_merge_conflicts, parse_result_to_chunks,
    synthesize_conflict_markers, synthesize_conflict_markers_with_labels, ConflictErrorKind,
    ConflictLineRange, ConflictParseError, ConflictParseResult, ConflictRegion,
    ConflictResolution, MergeChunk, MergeEditor, ThreeWayMergeEngine, ThreeWayMergeResult,
};
pub use model::{
    byte_offset_to_utf16_col, display_col_to_utf16_col, display_x_col_to_utf16_col,
    grapheme_display_width, str_display_width, utf16_col_to_byte_offset, utf16_col_to_display_col,
    Piece, PieceSource, PieceTable, TextEdit, TypingEditKind, UndoElement, UndoRedoStack,
    WorkspaceFileEdit, WorkspaceUndoElement, WorkspaceUndoOutcome, WorkspaceUndoStack,
};
pub use snippets::{
    convert_expanded_snippet_to_crlf, expand_snippet_with_context, ExpandedSnippet,
    SnippetContext, SnippetDefinition, SnippetNode, SnippetRegistry, SnippetSession,
    SnippetTransform, TabstopGroup, TabstopSite,
};
pub use syntax::{
    load_textmate_contribution, map_semantic_token_to_scope, map_tm_scope_to_syntax_scope,
    overlay_semantic_tokens, CGrammar, CppGrammar, CssGrammar, GoGrammar, Grammar,
    GrammarContribution, GrammarRegistry, GrammarState, HtmlGrammar, JavaScriptGrammar,
    JsonGrammar, MarkdownGrammar, PlainTextGrammar, PythonGrammar, RustGrammar,
    SemanticTokenOverlay, SemanticTokenSpan, SyntaxHighlighter, SyntaxScope, TextMateGrammar,
    TextMateStackFrame, TokenMetadata, TokenSpan, TomlGrammar, TypeScriptGrammar, YamlGrammar,
};
#[cfg(feature = "desktop")]
pub use syntax::{TreeSitterDocument, TreeSitterEngine};
pub use view::{
    codelens_vertical_offset_for_line, compute_codelens_view_zones, compute_sticky_scroll_from_symbols,
    compute_sticky_scroll_lines, compute_visible_brackets, compute_visible_brackets_with_cursor,
    hit_test_codelens, hit_test_codelens_above_line, hit_test_sticky_scroll, parse_markdown_hover,
    render_codelens_view_zone_above_line, render_inline_annotations,
    render_inline_annotations_themed, render_line_with_inlay_hints, render_markdown_hover_popover,
    render_sticky_scroll, render_sticky_scroll_with_hover, ActiveBracketGuide, BracketAnalysis,
    BracketColorConfig, BracketGuide, BracketSpan, ClipboardReadFn, ClipboardWriteFn,
    CodeLensPlacement, CodeLensViewZone, CommentConfig, ContextMenuAction, ContextMenuItem,
    DecorationAttachmentStyle, DecorationTypeOptions, EditorAction, EditorCodeLens,
    EditorCommentThread, EditorContextMenu, EditorDecorationItem, EditorDocumentLink,
    EditorGutterAction, EditorInlayHint, EditorView, HorizontalBracketGuide, InlayLineLayout,
    InlayLineSegment, LspHoverInfo, MarkdownBlock, MarkdownSpan, MinimapAutohide,
    MinimapGitChangeKind, MinimapMarkers, MinimapRenderMode, MinimapSectionHeader, MinimapSide,
    MinimapState, PeekKind, PeekLocationItem, PeekPreviewEdit, PeekViewWidget, RenameInputWidget,
    ScrollbarAxis, SignatureEntry, SignatureHelpWidget, SignatureParamInfo, StickyScrollConfig,
    StickyScrollLine, StickyScrollModel, StickyScrollScopeSource, StickyScrollSymbol,
    StickyScrollSymbolKind, WordWrapMode, WrappingIndent,
};
pub use viewmodel::{
    DecorationKind, DecorationModel, DiagnosticSeverity, EditorDiagnostic, LineDecoration,
    OverviewRulerMarker, TextEditorDecorationType, VisualLayout, WrapSegment,
};

