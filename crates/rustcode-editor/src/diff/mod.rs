//! Diff engine and editable diff editor display lists.

pub mod accessible_viewer;
pub mod engine;
pub mod myers;
pub mod view;

pub use accessible_viewer::{
    build_hunk_lines, format_hunk_announcement, AccessibleDiffLine, AccessibleDiffLineKind,
    AccessibleDiffViewerState,
};
pub use engine::{
    compute_full_diff, compute_hidden_regions, compute_line_diff, compute_line_hunks,
    compute_word_diff, detect_moved_blocks, myers_linear_hunks, split_diff_lines, FullDiffResult,
    HiddenRegion, LineHunk, LineWordDiff, MovedBlock, WordSpan,
};
pub use myers::{
    myers_diff, DiffCell, DiffChange, DiffModel, DiffOpKind, DiffViewMode, EditOp, InlineDiffRow,
    SideBySideDiffRow,
};
pub use view::{DiffEditorView, DiffHunkAction, DiffPane, HunkStagePatch};
