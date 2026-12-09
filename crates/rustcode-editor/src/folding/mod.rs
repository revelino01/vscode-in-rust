//! Code folding range detection (LSP `textDocument/foldingRange`, brace, indentation,
//! comment, import, marker, and manual), Fold Levels 1–7, kind-specific folding,
//! visible-line navigation, and serializable persistent fold state.

#![forbid(unsafe_code)]

use crate::model::piece_table::PieceTable;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum FoldingRangeKind {
    #[default]
    Region,
    Comment,
    Imports,
    Brace,
    Indentation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldingRange {
    /// 0-based inclusive header line (remains visible when collapsed).
    pub start_line: usize,
    /// 0-based inclusive last line of the folded block (hidden when collapsed).
    /// Invariant: `end_line > start_line`.
    pub end_line: usize,
    pub kind: FoldingRangeKind,
}

impl FoldingRange {
    pub fn new(start_line: usize, end_line: usize, kind: FoldingRangeKind) -> Self {
        Self {
            start_line,
            end_line,
            kind,
        }
    }
}

/// LSP `textDocument/foldingRange` item convertible into a `FoldingRange`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspFoldingRange {
    pub start_line: usize,
    pub start_character: Option<usize>,
    pub end_line: usize,
    pub end_character: Option<usize>,
    /// Optional LSP kind string (`"comment"`, `"imports"`, `"region"`).
    pub kind: Option<String>,
    pub collapsed_text: Option<String>,
}

impl LspFoldingRange {
    pub fn into_folding_range(self) -> Option<FoldingRange> {
        if self.end_line <= self.start_line {
            return None;
        }
        let kind = match self.kind.as_deref() {
            Some("comment") => FoldingRangeKind::Comment,
            Some("imports") => FoldingRangeKind::Imports,
            Some("region") => FoldingRangeKind::Region,
            _ => FoldingRangeKind::Brace,
        };
        Some(FoldingRange::new(self.start_line, self.end_line, kind))
    }
}

/// Custom language folding marker prefixes (e.g., `#region` / `#endregion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldingMarkers {
    pub start_marker: String,
    pub end_marker: String,
}

/// Serializable persistent fold state stored across sessions per document URI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FoldingPersistenceState {
    pub version: u32,
    pub collapsed_starts: Vec<usize>,
    pub manual_ranges: Vec<FoldingRange>,
}

impl FoldingPersistenceState {
    pub const CURRENT_VERSION: u32 = 1;
}

#[derive(Debug)]
enum CompiledMarkerRegex {
    Fast(regex::Regex),
    Fancy(fancy_regex::Regex),
}

impl CompiledMarkerRegex {
    fn compile(pattern: &str) -> Option<Self> {
        if let Ok(re) = regex::Regex::new(pattern) {
            return Some(Self::Fast(re));
        }
        fancy_regex::Regex::new(pattern).ok().map(Self::Fancy)
    }

    #[inline]
    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Fast(re) => re.is_match(line),
            Self::Fancy(re) => re.is_match(line).unwrap_or(false),
        }
    }
}

fn pattern_requires_ascii_region(pattern: &str) -> bool {
    if pattern.contains('|') {
        return false;
    }
    let lower = pattern.to_ascii_lowercase();
    let Some(pos) = lower.find("region") else {
        return false;
    };
    let after = lower.as_bytes().get(pos + 6).copied();
    if matches!(after, Some(b'?' | b'*' | b'{')) {
        return false;
    }
    // Reject if inside an optional group or character class before `region`.
    let before = &lower.as_bytes()[..pos];
    let mut in_class = false;
    let mut escaped = false;
    let mut open_parens = 0usize;
    for &b in before {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'(' if !in_class => open_parens += 1,
            b')' if !in_class => open_parens = open_parens.saturating_sub(1),
            _ => {}
        }
    }
    !in_class && open_parens == 0
}

#[inline]
fn contains_ascii_region_ci(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 6 {
        return false;
    }
    bytes.windows(6).any(|w| {
        (w[0] | 0x20) == b'r'
            && (w[1] | 0x20) == b'e'
            && (w[2] | 0x20) == b'g'
            && (w[3] | 0x20) == b'i'
            && (w[4] | 0x20) == b'o'
            && (w[5] | 0x20) == b'n'
    })
}

#[derive(Debug, Clone)]
struct RegexFoldingMarkers {
    start_pattern: Arc<str>,
    end_pattern: Arc<str>,
    start: Arc<CompiledMarkerRegex>,
    end: Arc<CompiledMarkerRegex>,
    requires_region: bool,
}

type FoldingMarkerCache = HashMap<(String, String), Option<RegexFoldingMarkers>>;

fn cached_regex_folding_markers(start_pat: &str, end_pat: &str) -> Option<RegexFoldingMarkers> {
    static CACHE: OnceLock<parking_lot::Mutex<FoldingMarkerCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| parking_lot::Mutex::new(HashMap::new()));
    let key = (start_pat.to_string(), end_pat.to_string());
    {
        let guard = cache.lock();
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }
    let compiled = match (
        CompiledMarkerRegex::compile(start_pat),
        CompiledMarkerRegex::compile(end_pat),
    ) {
        (Some(start), Some(end)) => Some(RegexFoldingMarkers {
            start_pattern: Arc::from(start_pat),
            end_pattern: Arc::from(end_pat),
            start: Arc::new(start),
            end: Arc::new(end),
            requires_region: pattern_requires_ascii_region(start_pat)
                && pattern_requires_ascii_region(end_pat),
        }),
        _ => None,
    };
    let mut guard = cache.lock();
    if guard.len() >= 128 {
        guard.clear();
    }
    guard.insert(key, compiled.clone());
    compiled
}

#[derive(Debug, Clone, Default)]
pub struct FoldingModel {
    ranges: Vec<FoldingRange>,
    lsp_ranges: Vec<FoldingRange>,
    manual_ranges: Vec<FoldingRange>,
    custom_markers: Option<FoldingMarkers>,
    regex_markers: Option<RegexFoldingMarkers>,
    pub collapsed: BTreeSet<usize>,
}

impl FoldingModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ranges(&self) -> &[FoldingRange] {
        &self.ranges
    }

    pub fn lsp_ranges(&self) -> &[FoldingRange] {
        &self.lsp_ranges
    }

    pub fn manual_ranges(&self) -> &[FoldingRange] {
        &self.manual_ranges
    }

    pub fn range_at(&self, start_line: usize) -> Option<&FoldingRange> {
        self.ranges
            .iter()
            .filter(|r| r.start_line == start_line)
            .max_by_key(|r| r.end_line)
    }

    pub fn is_foldable(&self, line: usize) -> bool {
        self.ranges
            .binary_search_by_key(&line, |r| r.start_line)
            .is_ok()
    }

    pub fn is_collapsed(&self, line: usize) -> bool {
        self.collapsed.contains(&line)
    }

    pub fn has_collapsed(&self) -> bool {
        !self.collapsed.is_empty()
    }

    /// Set custom marker folding pairs (substring match).
    pub fn set_custom_markers(&mut self, markers: Option<FoldingMarkers>) {
        self.custom_markers = markers;
    }

    /// Set regex-based folding start/end markers (from `language-configuration.json` `folding.markers`).
    pub fn set_regex_markers(&mut self, start_pattern: Option<&str>, end_pattern: Option<&str>) {
        self.regex_markers = match (start_pattern, end_pattern) {
            (Some(s), Some(e)) if !s.is_empty() && !e.is_empty() => {
                if self
                    .regex_markers
                    .as_ref()
                    .is_some_and(|cur| &*cur.start_pattern == s && &*cur.end_pattern == e)
                {
                    return;
                }
                cached_regex_folding_markers(s, e)
            }
            _ => None,
        };
    }

    /// Returns `true` when `markers` describe the exact same regex folding patterns already loaded.
    pub fn has_same_language_folding_markers(
        &self,
        markers: Option<&crate::language_config::FoldingMarkers>,
    ) -> bool {
        match (
            &self.regex_markers,
            markers.and_then(|m| match (m.start.as_deref(), m.end.as_deref()) {
                (Some(s), Some(e)) if !s.is_empty() && !e.is_empty() => Some((s, e)),
                _ => None,
            }),
        ) {
            (None, None) => true,
            (Some(cur), Some((s, e))) => &*cur.start_pattern == s && &*cur.end_pattern == e,
            _ => false,
        }
    }

    /// Sync folding markers directly from a [`crate::language_config::FoldingMarkers`] definition.
    pub fn set_language_folding_markers(
        &mut self,
        markers: Option<&crate::language_config::FoldingMarkers>,
    ) {
        let Some(m) = markers else {
            self.regex_markers = None;
            return;
        };
        self.set_regex_markers(m.start.as_deref(), m.end.as_deref());
    }

    /// Supply ranges received from LSP `textDocument/foldingRange`.
    /// Preserves existing collapsed states whose start lines remain valid and keeps manual ranges.
    pub fn set_lsp_ranges(&mut self, lsp: Vec<LspFoldingRange>, line_count: usize) {
        self.lsp_ranges = lsp
            .into_iter()
            .filter_map(LspFoldingRange::into_folding_range)
            .filter(|r| r.end_line < line_count)
            .collect();
        self.rebuild_effective_ranges_from_lsp(line_count);
    }

    /// Clear LSP folding ranges so subsequent `recompute` uses local syntax/indentation detection.
    pub fn clear_lsp_ranges(&mut self) {
        self.lsp_ranges.clear();
    }

    fn rebuild_effective_ranges_from_lsp(&mut self, line_count: usize) {
        if self.lsp_ranges.is_empty() {
            return;
        }
        let mut combined = self.lsp_ranges.clone();
        for mr in &self.manual_ranges {
            if mr.end_line < line_count && mr.end_line > mr.start_line {
                combined.push(mr.clone());
            }
        }
        self.ranges = combined;
        self.normalize_ranges();
        let valid_starts: BTreeSet<usize> = self.ranges.iter().map(|r| r.start_line).collect();
        self.collapsed.retain(|s| valid_starts.contains(s));
    }

    pub fn fold(&mut self, line: usize) -> bool {
        if self.is_foldable(line) {
            self.collapsed.insert(line)
        } else {
            false
        }
    }

    pub fn unfold(&mut self, line: usize) -> bool {
        self.collapsed.remove(&line)
    }

    pub fn toggle_fold(&mut self, line: usize) -> Option<bool> {
        if !self.is_foldable(line) {
            return None;
        }
        if self.collapsed.contains(&line) {
            self.collapsed.remove(&line);
            Some(false)
        } else {
            self.collapsed.insert(line);
            Some(true)
        }
    }

    pub fn fold_all(&mut self) {
        for r in &self.ranges {
            self.collapsed.insert(r.start_line);
        }
    }

    pub fn unfold_all(&mut self) {
        self.collapsed.clear();
    }

    /// Cheap deterministic fingerprint of the active collapsed fold ranges `(start_line, end_line)`.
    /// Allows `VisualLayout` caching to detect any fold/unfold/recompute/shift mutation in
    /// O(#collapsed_folds) with zero heap allocations.
    pub fn collapsed_fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (self.collapsed.len() as u64);
        for &start in &self.collapsed {
            let end = self.range_at(start).map_or(start, |r| r.end_line);
            h ^= start as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
            h ^= end as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// Fold all ranges recursively starting at or nested inside `line`.
    pub fn fold_recursively(&mut self, line: usize) -> usize {
        let Some(root) = self.range_at(line).cloned() else {
            return 0;
        };
        let mut count = 0usize;
        for r in &self.ranges {
            if r.start_line >= root.start_line
                && r.end_line <= root.end_line
                && self.collapsed.insert(r.start_line)
            {
                count += 1;
            }
        }
        count
    }

    /// Unfold `line` and every nested range contained within it.
    pub fn unfold_recursively(&mut self, line: usize) -> usize {
        let Some(root) = self.range_at(line).cloned() else {
            return 0;
        };
        let mut count = 0usize;
        for r in &self.ranges {
            if r.start_line >= root.start_line
                && r.end_line <= root.end_line
                && self.collapsed.remove(&r.start_line)
            {
                count += 1;
            }
        }
        count
    }

    /// Toggle collapse state recursively for the region at or enclosing `line`.
    /// If collapsed, unfolds it and all nested descendants; if unfolded, folds it and
    /// all nested descendants. Returns the number of regions whose state changed.
    pub fn toggle_fold_recursively(&mut self, line: usize) -> usize {
        self.toggle_fold_recursively_at_lines(&[line])
    }

    /// Toggle collapse state recursively across multiple cursor `lines`.
    /// Duplicate targets and targets strictly inside another selected target are
    /// deduplicated so every selected region flips consistently.
    /// Returns the number of regions whose state changed.
    pub fn toggle_fold_recursively_at_lines(&mut self, lines: &[usize]) -> usize {
        let mut raw_targets: Vec<(usize, usize, bool)> = Vec::new();
        for &line in lines {
            let target_start = if self.is_collapsed(line) {
                Some(line)
            } else {
                self.find_enclosing_collapsed_fold(line)
                    .or_else(|| self.find_enclosing_fold(line))
            };
            if let Some(start) = target_start {
                if let Some(range) = self.range_at(start) {
                    raw_targets.push((range.start_line, range.end_line, self.is_collapsed(start)));
                }
            }
        }
        if raw_targets.is_empty() {
            return 0;
        }
        raw_targets.sort_unstable_by_key(|&(start, end, _)| (start, std::cmp::Reverse(end)));
        raw_targets.dedup_by_key(|t| t.0);

        let mut top_targets: Vec<(usize, usize, bool)> = Vec::with_capacity(raw_targets.len());
        for (start, end, was_collapsed) in raw_targets {
            let covered_by_outer = top_targets
                .iter()
                .any(|&(os, oe, _)| start > os && end <= oe);
            if !covered_by_outer {
                top_targets.push((start, end, was_collapsed));
            }
        }

        let mut changed = 0usize;
        for (start, _, was_collapsed) in top_targets {
            if was_collapsed {
                changed += self.unfold_recursively(start);
            } else {
                changed += self.fold_recursively(start);
            }
        }
        changed
    }

    /// Fold every foldable region EXCEPT regions intersecting or enclosing any
    /// `(start_line, end_line)` in `line_ranges` (including all ancestor regions so
    /// active cursor lines remain visible). Returns the number of newly collapsed regions.
    pub fn fold_all_except(&mut self, line_ranges: &[(usize, usize)]) -> usize {
        let mut excluded_starts = BTreeSet::new();
        for r in &self.ranges {
            if line_ranges.iter().any(|&(a, b)| {
                let (s, e) = if a <= b { (a, b) } else { (b, a) };
                r.start_line <= e && r.end_line >= s
            }) {
                excluded_starts.insert(r.start_line);
            }
        }
        let mut count = 0usize;
        for r in &self.ranges {
            if !excluded_starts.contains(&r.start_line) && self.collapsed.insert(r.start_line) {
                count += 1;
            }
        }
        count
    }

    /// Unfold every collapsed region EXCEPT regions intersecting or enclosing any
    /// `(start_line, end_line)` in `line_ranges` (and any nested folds hidden strictly
    /// inside an excluded region that is itself collapsed). Returns the number of
    /// unfolded regions.
    pub fn unfold_all_except(&mut self, line_ranges: &[(usize, usize)]) -> usize {
        if self.collapsed.is_empty() {
            return 0;
        }
        let mut excluded_starts = BTreeSet::new();
        for r in &self.ranges {
            if line_ranges.iter().any(|&(a, b)| {
                let (s, e) = if a <= b { (a, b) } else { (b, a) };
                r.start_line <= e && r.end_line >= s
            }) {
                excluded_starts.insert(r.start_line);
            }
        }
        let excluded_collapsed_spans: Vec<(usize, usize)> = excluded_starts
            .iter()
            .filter(|start| self.collapsed.contains(start))
            .filter_map(|&start| self.range_at(start).map(|r| (r.start_line, r.end_line)))
            .collect();

        let to_unfold: Vec<usize> = self
            .collapsed
            .iter()
            .copied()
            .filter(|&start| {
                if excluded_starts.contains(&start) {
                    return false;
                }
                let hidden_in_excluded = self.range_at(start).is_some_and(|r| {
                    excluded_collapsed_spans
                        .iter()
                        .any(|&(cs, ce)| r.start_line > cs && r.end_line <= ce)
                });
                !hidden_in_excluded
            })
            .collect();

        let count = to_unfold.len();
        for start in to_unfold {
            self.collapsed.remove(&start);
        }
        count
    }

    /// Computes 1-based nesting depth (`1..`) for each range in `self.ranges`.
    /// Level 1 = outermost top-level ranges; level 2 = direct children of level 1; etc.
    pub fn range_levels(&self) -> Vec<(usize, usize)> {
        // Use outermost range per start_line for canonical nesting computation.
        let mut unique: Vec<&FoldingRange> = Vec::new();
        for r in &self.ranges {
            if let Some(last) = unique.last_mut() {
                if last.start_line == r.start_line {
                    if r.end_line > last.end_line {
                        *last = r;
                    }
                    continue;
                }
            }
            unique.push(r);
        }

        let mut stack: Vec<usize> = Vec::new(); // end_line of enclosing ranges
        let mut levels = Vec::with_capacity(unique.len());
        for r in unique {
            while let Some(&top_end) = stack.last() {
                if r.start_line > top_end {
                    stack.pop();
                } else {
                    break;
                }
            }
            let level = stack.len() + 1;
            levels.push((r.start_line, level));
            stack.push(r.end_line);
        }
        levels
    }

    /// VS Code `editor.foldLevel1` .. `editor.foldLevel7`:
    /// Folds all ranges at nesting `level` (`1..=7`) while unfolding ranges at shallower levels
    /// (`< level`) so the target nesting depth is cleanly revealed.
    /// Returns the number of ranges folded at `level`.
    pub fn fold_level(&mut self, level: usize) -> usize {
        if !(1..=7).contains(&level) {
            return 0;
        }
        let levels = self.range_levels();
        let mut folded = 0usize;
        for (start_line, depth) in levels {
            if depth < level {
                self.collapsed.remove(&start_line);
            } else if depth == level {
                self.collapsed.insert(start_line);
                folded += 1;
            }
        }
        folded
    }

    /// Unfolds all ranges at nesting depth `<= level` (`1..=7`).
    pub fn unfold_level(&mut self, level: usize) -> usize {
        if !(1..=7).contains(&level) {
            return 0;
        }
        let levels = self.range_levels();
        let mut unfolded = 0usize;
        for (start_line, depth) in levels {
            if depth <= level && self.collapsed.remove(&start_line) {
                unfolded += 1;
            }
        }
        unfolded
    }

    /// Fold all ranges matching `kind`.
    pub fn fold_by_kind(&mut self, kind: FoldingRangeKind) -> usize {
        let mut count = 0usize;
        for r in &self.ranges {
            if r.kind == kind && self.collapsed.insert(r.start_line) {
                count += 1;
            }
        }
        count
    }

    /// Unfold all ranges matching `kind`.
    pub fn unfold_by_kind(&mut self, kind: FoldingRangeKind) -> usize {
        let mut count = 0usize;
        for r in &self.ranges {
            if r.kind == kind && self.collapsed.remove(&r.start_line) {
                count += 1;
            }
        }
        count
    }

    /// Fold all comment blocks (`FoldingRangeKind::Comment`).
    pub fn fold_all_comments(&mut self) -> usize {
        self.fold_by_kind(FoldingRangeKind::Comment)
    }

    /// Fold all `#region` / marker blocks (`FoldingRangeKind::Region`).
    pub fn fold_all_regions(&mut self) -> usize {
        self.fold_by_kind(FoldingRangeKind::Region)
    }

    /// Unfold all `#region` / marker blocks (`FoldingRangeKind::Region`).
    pub fn unfold_all_regions(&mut self) -> usize {
        self.unfold_by_kind(FoldingRangeKind::Region)
    }

    /// Fold all import / `use` blocks (`FoldingRangeKind::Imports`).
    pub fn fold_all_imports(&mut self) -> usize {
        self.fold_by_kind(FoldingRangeKind::Imports)
    }

    /// Create and immediately collapse a manual folding range (`Create Folding Range from Selection`).
    pub fn create_manual_fold(&mut self, start_line: usize, end_line: usize) -> bool {
        if end_line <= start_line {
            return false;
        }
        let range = FoldingRange::new(start_line, end_line, FoldingRangeKind::Region);
        self.add_range(range);
        self.collapsed.insert(start_line);
        true
    }

    /// Remove a manual folding range starting at `start_line` and unfold it.
    pub fn remove_manual_fold(&mut self, start_line: usize) -> bool {
        let before = self.manual_ranges.len();
        self.manual_ranges.retain(|r| r.start_line != start_line);
        let removed = self.manual_ranges.len() < before;
        if removed {
            self.collapsed.remove(&start_line);
            self.ranges.retain(|r| {
                r.start_line != start_line
                    || self.lsp_ranges.iter().any(|l| l.start_line == start_line)
            });
        }
        removed
    }

    pub fn add_range(&mut self, range: FoldingRange) {
        if range.end_line <= range.start_line {
            return;
        }
        self.manual_ranges.push(range.clone());
        self.ranges.push(range);
        self.normalize_ranges();
    }

    pub fn clear_manual_ranges(&mut self) {
        if self.manual_ranges.is_empty() {
            return;
        }
        let manual_set: BTreeSet<(usize, usize)> = self
            .manual_ranges
            .iter()
            .map(|r| (r.start_line, r.end_line))
            .collect();
        self.manual_ranges.clear();
        self.ranges
            .retain(|r| !manual_set.contains(&(r.start_line, r.end_line)));
        let valid_starts: BTreeSet<usize> = self.ranges.iter().map(|r| r.start_line).collect();
        self.collapsed.retain(|s| valid_starts.contains(s));
    }

    /// Capture serializable persistent fold state (collapsed line starts + manual ranges).
    pub fn save_state(&self) -> FoldingPersistenceState {
        FoldingPersistenceState {
            version: FoldingPersistenceState::CURRENT_VERSION,
            collapsed_starts: self.collapsed.iter().copied().collect(),
            manual_ranges: self.manual_ranges.clone(),
        }
    }

    /// Restore persistent fold state onto an already computed folding model.
    pub fn restore_state(&mut self, state: &FoldingPersistenceState, line_count: usize) {
        for mr in &state.manual_ranges {
            if mr.end_line < line_count && mr.end_line > mr.start_line {
                if !self.manual_ranges.contains(mr) {
                    self.manual_ranges.push(mr.clone());
                }
                self.ranges.push(mr.clone());
            }
        }
        self.normalize_ranges();
        let valid_starts: BTreeSet<usize> = self.ranges.iter().map(|r| r.start_line).collect();
        self.collapsed.clear();
        for &s in &state.collapsed_starts {
            if s < line_count && valid_starts.contains(&s) {
                self.collapsed.insert(s);
            }
        }
    }

    /// Serialize persistent fold state to JSON.
    pub fn to_persistent_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.save_state())
    }

    /// Deserialize and restore persistent fold state from JSON.
    pub fn restore_from_persistent_json(
        &mut self,
        json: &str,
        line_count: usize,
    ) -> Result<(), serde_json::Error> {
        let state: FoldingPersistenceState = serde_json::from_str(json)?;
        self.restore_state(&state, line_count);
        Ok(())
    }

    pub fn is_line_hidden(&self, line: usize) -> bool {
        if self.collapsed.is_empty() {
            return false;
        }
        for &start in &self.collapsed {
            if start >= line {
                break;
            }
            if let Some(range) = self.range_at(start) {
                if line <= range.end_line {
                    return true;
                }
            }
        }
        false
    }

    /// If `line` is hidden inside a collapsed range, returns the outermost collapsed
    /// header line that hides `line`.
    pub fn enclosing_collapsed_start(&self, line: usize) -> Option<usize> {
        for &start in &self.collapsed {
            if start >= line {
                break;
            }
            if let Some(range) = self.range_at(start) {
                if line <= range.end_line {
                    return Some(start);
                }
            }
        }
        None
    }

    pub fn next_visible_line(&self, line: usize, line_count: usize) -> Option<usize> {
        let start = line.saturating_add(1);
        (start..line_count).find(|&l| !self.is_line_hidden(l))
    }

    pub fn prev_visible_line(&self, line: usize) -> Option<usize> {
        (0..line).rev().find(|&l| !self.is_line_hidden(l))
    }

    pub fn visible_lines(&self, line_count: usize) -> Vec<usize> {
        if self.collapsed.is_empty() {
            return (0..line_count).collect();
        }
        (0..line_count)
            .filter(|&l| !self.is_line_hidden(l))
            .collect()
    }

    pub fn visible_line_count(&self, line_count: usize) -> usize {
        if self.collapsed.is_empty() {
            return line_count;
        }
        (0..line_count)
            .filter(|&l| !self.is_line_hidden(l))
            .count()
    }

    pub fn buffer_line_to_visible_index(
        &self,
        buffer_line: usize,
        line_count: usize,
    ) -> Option<usize> {
        if buffer_line >= line_count || self.is_line_hidden(buffer_line) {
            return None;
        }
        if self.collapsed.is_empty() {
            return Some(buffer_line);
        }
        let mut vis = 0usize;
        for l in 0..buffer_line {
            if !self.is_line_hidden(l) {
                vis += 1;
            }
        }
        Some(vis)
    }

    pub fn visible_index_to_buffer_line(
        &self,
        visible_idx: usize,
        line_count: usize,
    ) -> Option<usize> {
        if self.collapsed.is_empty() {
            return (visible_idx < line_count).then_some(visible_idx);
        }
        let mut vis = 0usize;
        for l in 0..line_count {
            if !self.is_line_hidden(l) {
                if vis == visible_idx {
                    return Some(l);
                }
                vis += 1;
            }
        }
        None
    }

    /// Returns the innermost foldable range start_line containing `line` (`start_line <= line <= end_line`).
    pub fn find_enclosing_fold(&self, line: usize) -> Option<usize> {
        self.ranges
            .iter()
            .filter(|r| r.start_line <= line && line <= r.end_line)
            .max_by_key(|r| r.start_line)
            .map(|r| r.start_line)
    }

    /// Returns the innermost collapsed range start_line containing `line` (`start_line <= line <= end_line`).
    pub fn find_enclosing_collapsed_fold(&self, line: usize) -> Option<usize> {
        self.collapsed
            .iter()
            .copied()
            .filter(|&start| {
                start <= line
                    && self
                        .range_at(start)
                        .is_some_and(|r| line <= r.end_line)
            })
            .max()
    }

    /// Unfolds any collapsed range strictly containing `line` (`start_line < line <= end_line`).
    /// Returns `true` if at least one range was unfolded.
    pub fn unfold_containing(&mut self, line: usize) -> bool {
        let to_unfold: Vec<usize> = self
            .collapsed
            .iter()
            .copied()
            .filter(|&start| {
                start < line
                    && self
                        .range_at(start)
                        .is_some_and(|r| line <= r.end_line)
            })
            .collect();
        if to_unfold.is_empty() {
            return false;
        }
        for start in to_unfold {
            self.collapsed.remove(&start);
        }
        true
    }

    pub fn compute_from_buffer(&mut self, buf: &PieceTable, language_id: Option<&str>) {
        self.collapsed.clear();
        self.lsp_ranges.clear();
        self.recompute_internal(buf, language_id);
    }

    pub fn recompute(&mut self, buf: &PieceTable, language_id: Option<&str>) {
        self.recompute_internal(buf, language_id);
        if !self.collapsed.is_empty() {
            let valid_starts: BTreeSet<usize> = self.ranges.iter().map(|r| r.start_line).collect();
            self.collapsed.retain(|s| valid_starts.contains(s));
        }
    }

    pub fn shift_lines_for_edit(&mut self, edit_start_line: usize, lines_delta: isize) {
        if lines_delta == 0 {
            return;
        }
        let mut next_collapsed = BTreeSet::new();
        for &start in &self.collapsed {
            if start <= edit_start_line {
                next_collapsed.insert(start);
            } else if lines_delta > 0 {
                next_collapsed.insert(start.saturating_add(lines_delta as usize));
            } else {
                let del = (-lines_delta) as usize;
                if start > edit_start_line.saturating_add(del) {
                    next_collapsed.insert(start - del);
                }
            }
        }
        self.collapsed = next_collapsed;

        shift_range_list(&mut self.manual_ranges, edit_start_line, lines_delta);
        shift_range_list(&mut self.lsp_ranges, edit_start_line, lines_delta);
    }

    pub fn adjust_for_edit(
        &mut self,
        edit_start_line: usize,
        lines_delta: isize,
        buf: &PieceTable,
        language_id: Option<&str>,
    ) {
        self.shift_lines_for_edit(edit_start_line, lines_delta);
        self.recompute(buf, language_id);
    }

    fn recompute_internal(&mut self, buf: &PieceTable, language_id: Option<&str>) {
        if buf.len() >= crate::LARGE_FILE_BYTE_THRESHOLD
            || buf.line_count() >= crate::LARGE_FILE_LINE_THRESHOLD
        {
            self.ranges.clear();
            return;
        }
        let line_count = buf.line_count();
        let mut detected = if !self.lsp_ranges.is_empty() {
            self.lsp_ranges
                .iter()
                .filter(|r| r.end_line < line_count && r.end_line > r.start_line)
                .cloned()
                .collect()
        } else {
            detect_ranges(
                buf,
                language_id,
                self.custom_markers.as_ref(),
                self.regex_markers.as_ref(),
            )
        };
        for mr in &self.manual_ranges {
            if mr.end_line < line_count && mr.end_line > mr.start_line {
                detected.push(mr.clone());
            }
        }
        self.ranges = detected;
        self.normalize_ranges();
    }

    fn normalize_ranges(&mut self) {
        self.ranges.retain(|r| r.end_line > r.start_line);
        let already_sorted = self
            .ranges
            .windows(2)
            .all(|w| (w[0].start_line, w[0].end_line) <= (w[1].start_line, w[1].end_line));
        if !already_sorted {
            self.ranges.sort_unstable_by(|a, b| {
                a.start_line
                    .cmp(&b.start_line)
                    .then_with(|| a.end_line.cmp(&b.end_line))
            });
        }
        self.ranges
            .dedup_by(|a, b| a.start_line == b.start_line && a.end_line == b.end_line);
    }
}

fn shift_range_list(list: &mut Vec<FoldingRange>, edit_start_line: usize, lines_delta: isize) {
    let mut next = Vec::with_capacity(list.len());
    for r in list.iter() {
        if r.end_line <= edit_start_line {
            next.push(r.clone());
        } else if lines_delta > 0 {
            let add = lines_delta as usize;
            let start_line = if r.start_line > edit_start_line {
                r.start_line.saturating_add(add)
            } else {
                r.start_line
            };
            let end_line = r.end_line.saturating_add(add);
            if end_line > start_line {
                next.push(FoldingRange::new(start_line, end_line, r.kind));
            }
        } else {
            let del = (-lines_delta) as usize;
            let del_end = edit_start_line.saturating_add(del);
            if r.start_line > edit_start_line && r.start_line <= del_end {
                continue;
            }
            let start_line = if r.start_line > del_end {
                r.start_line - del
            } else {
                r.start_line
            };
            let end_line = if r.end_line > del_end {
                r.end_line - del
            } else {
                edit_start_line.max(start_line)
            };
            if end_line > start_line {
                next.push(FoldingRange::new(start_line, end_line, r.kind));
            }
        }
    }
    *list = next;
}

#[inline]
fn feed_marker_line(
    line_idx: usize,
    line: &str,
    custom: Option<&FoldingMarkers>,
    regex: Option<&RegexFoldingMarkers>,
    stack: &mut Vec<usize>,
    ranges: &mut Vec<FoldingRange>,
) {
    if let Some(rm) = regex {
        if !rm.requires_region || contains_ascii_region_ci(line) {
            if rm.start.is_match(line) {
                stack.push(line_idx);
                return;
            }
            if rm.end.is_match(line) {
                if let Some(start) = stack.pop() {
                    if line_idx > start {
                        ranges.push(FoldingRange::new(start, line_idx, FoldingRangeKind::Region));
                    }
                }
                return;
            }
        }
    }
    let trimmed = line.trim();
    if let Some(m) = custom {
        if !m.start_marker.is_empty() && trimmed.contains(&m.start_marker) {
            stack.push(line_idx);
            return;
        }
        if !m.end_marker.is_empty() && trimmed.contains(&m.end_marker) {
            if let Some(start) = stack.pop() {
                if line_idx > start {
                    ranges.push(FoldingRange::new(start, line_idx, FoldingRangeKind::Region));
                }
            }
            return;
        }
    }

    // Standard multi-language region markers (`# region`, `<!-- #region`, `/* #region`, `-- #region`)
    let first = trimmed.as_bytes().first().copied();
    if !matches!(first, Some(b'#' | b'<' | b'/' | b'-')) {
        return;
    }
    let body = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("<!--"))
        .or_else(|| trimmed.strip_prefix("/*"))
        .or_else(|| trimmed.strip_prefix("--"))
        .map(str::trim_start);
    if let Some(b) = body {
        if b.starts_with("#region") || b.starts_with("region ") || b == "region" {
            stack.push(line_idx);
        } else if b.starts_with("#endregion") || b.starts_with("endregion") {
            if let Some(start) = stack.pop() {
                if line_idx > start {
                    ranges.push(FoldingRange::new(start, line_idx, FoldingRangeKind::Region));
                }
            }
        }
    }
}

fn detect_ranges(
    buf: &PieceTable,
    language_id: Option<&str>,
    custom_markers: Option<&FoldingMarkers>,
    regex_markers: Option<&RegexFoldingMarkers>,
) -> Vec<FoldingRange> {
    let lang = language_id.unwrap_or("plaintext").to_ascii_lowercase();
    let line_count = buf.line_count();
    if line_count <= 1 {
        return Vec::new();
    }

    let mut marker_stack: Vec<usize> = Vec::new();
    match lang.as_str() {
        "markdown" | "md" => {
            let mut ranges = Vec::new();
            let mut fence_start: Option<(usize, char, usize)> = None;
            let mut heading_stack: Vec<(usize, usize)> = Vec::new();
            let mut last_non_blank_line = 0usize;
            buf.for_each_line(|line_idx, line| {
                feed_markdown_line(
                    line_idx,
                    line,
                    &mut fence_start,
                    &mut heading_stack,
                    &mut last_non_blank_line,
                    &mut ranges,
                );
                feed_marker_line(
                    line_idx,
                    line,
                    custom_markers,
                    regex_markers,
                    &mut marker_stack,
                    &mut ranges,
                );
            });
            while let Some((top_line, _)) = heading_stack.pop() {
                if last_non_blank_line > top_line {
                    ranges.push(FoldingRange::new(
                        top_line,
                        last_non_blank_line,
                        FoldingRangeKind::Region,
                    ));
                }
            }
            ranges
        }
        "python" | "py" => {
            let mut ranges = Vec::new();
            let mut indent_stack: Vec<(usize, usize)> = Vec::new();
            let mut last_non_blank_line = 0usize;
            let mut import_start: Option<usize> = None;
            let mut import_end = 0usize;
            let mut comment_start: Option<usize> = None;
            let mut comment_end = 0usize;
            buf.for_each_line(|line_idx, line| {
                feed_indentation_line(
                    line_idx,
                    line,
                    &mut indent_stack,
                    &mut last_non_blank_line,
                    &mut ranges,
                );
                feed_import_comment_line(
                    line_idx,
                    line,
                    &lang,
                    &mut import_start,
                    &mut import_end,
                    &mut comment_start,
                    &mut comment_end,
                    &mut ranges,
                );
                feed_marker_line(
                    line_idx,
                    line,
                    custom_markers,
                    regex_markers,
                    &mut marker_stack,
                    &mut ranges,
                );
            });
            while let Some((top_line, _)) = indent_stack.pop() {
                if last_non_blank_line > top_line {
                    ranges.push(FoldingRange::new(
                        top_line,
                        last_non_blank_line,
                        FoldingRangeKind::Indentation,
                    ));
                }
            }
            flush_run(&mut import_start, import_end, FoldingRangeKind::Imports, &mut ranges);
            flush_run(&mut comment_start, comment_end, FoldingRangeKind::Comment, &mut ranges);
            ranges
        }
        "plaintext" | "text" | "" => {
            let mut ranges = Vec::new();
            let mut indent_stack: Vec<(usize, usize)> = Vec::new();
            let mut last_non_blank_line = 0usize;
            buf.for_each_line(|line_idx, line| {
                feed_indentation_line(
                    line_idx,
                    line,
                    &mut indent_stack,
                    &mut last_non_blank_line,
                    &mut ranges,
                );
                feed_marker_line(
                    line_idx,
                    line,
                    custom_markers,
                    regex_markers,
                    &mut marker_stack,
                    &mut ranges,
                );
            });
            while let Some((top_line, _)) = indent_stack.pop() {
                if last_non_blank_line > top_line {
                    ranges.push(FoldingRange::new(
                        top_line,
                        last_non_blank_line,
                        FoldingRangeKind::Indentation,
                    ));
                }
            }
            ranges
        }
        _ => {
            let mut brace_ranges = Vec::new();
            let mut extra_ranges = Vec::new();
            let mut brace_state = BraceScanState::new(&lang);
            let mut import_start: Option<usize> = None;
            let mut import_end = 0usize;
            let mut comment_start: Option<usize> = None;
            let mut comment_end = 0usize;
            buf.for_each_line(|line_idx, line| {
                brace_state.feed_line(line_idx, line, &mut brace_ranges);
                feed_import_comment_line(
                    line_idx,
                    line,
                    &lang,
                    &mut import_start,
                    &mut import_end,
                    &mut comment_start,
                    &mut comment_end,
                    &mut extra_ranges,
                );
                feed_marker_line(
                    line_idx,
                    line,
                    custom_markers,
                    regex_markers,
                    &mut marker_stack,
                    &mut extra_ranges,
                );
            });
            flush_run(
                &mut import_start,
                import_end,
                FoldingRangeKind::Imports,
                &mut extra_ranges,
            );
            flush_run(
                &mut comment_start,
                comment_end,
                FoldingRangeKind::Comment,
                &mut extra_ranges,
            );
            if brace_ranges.is_empty() {
                brace_ranges = detect_indentation_ranges(buf);
            }
            brace_ranges.extend(extra_ranges);
            brace_ranges
        }
    }
}

#[inline]
fn flush_run(
    start: &mut Option<usize>,
    end: usize,
    kind: FoldingRangeKind,
    out: &mut Vec<FoldingRange>,
) {
    if let Some(s) = start.take() {
        if end > s {
            out.push(FoldingRange::new(s, end, kind));
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn feed_import_comment_line(
    line_idx: usize,
    line: &str,
    lang: &str,
    import_start: &mut Option<usize>,
    import_end: &mut usize,
    comment_start: &mut Option<usize>,
    comment_end: &mut usize,
    ranges: &mut Vec<FoldingRange>,
) {
    let trimmed = line.trim();
    if is_import_line(trimmed, lang) {
        flush_run(comment_start, *comment_end, FoldingRangeKind::Comment, ranges);
        if import_start.is_none() {
            *import_start = Some(line_idx);
        }
        *import_end = line_idx;
        return;
    }
    if is_single_line_comment(trimmed, lang) {
        flush_run(import_start, *import_end, FoldingRangeKind::Imports, ranges);
        if comment_start.is_none() {
            *comment_start = Some(line_idx);
        }
        *comment_end = line_idx;
        return;
    }
    flush_run(import_start, *import_end, FoldingRangeKind::Imports, ranges);
    flush_run(comment_start, *comment_end, FoldingRangeKind::Comment, ranges);
}

#[inline]
fn feed_markdown_line(
    line_idx: usize,
    line: &str,
    fence_start: &mut Option<(usize, char, usize)>,
    heading_stack: &mut Vec<(usize, usize)>,
    last_non_blank_line: &mut usize,
    ranges: &mut Vec<FoldingRange>,
) {
    let trimmed = line.trim_start();
    if !trimmed.is_empty() {
        let first = trimmed.chars().next();
        if let Some(fc) = first.filter(|&c| c == '`' || c == '~') {
            let flen = trimmed.chars().take_while(|&c| c == fc).count();
            if flen >= 3 {
                if let Some((start, open_ch, open_len)) = *fence_start {
                    if fc == open_ch
                        && flen >= open_len
                        && trimmed[flen * fc.len_utf8()..].trim().is_empty()
                    {
                        if line_idx > start {
                            ranges.push(FoldingRange::new(
                                start,
                                line_idx,
                                FoldingRangeKind::Region,
                            ));
                        }
                        *fence_start = None;
                        *last_non_blank_line = line_idx;
                        return;
                    }
                } else {
                    *fence_start = Some((line_idx, fc, flen));
                    *last_non_blank_line = line_idx;
                    return;
                }
            }
        }

        if fence_start.is_none() && trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|&c| c == '#').count();
            let after = trimmed[hashes..].chars().next();
            if (1..=6).contains(&hashes)
                && (after.is_none() || matches!(after, Some(' ' | '\t')))
            {
                while let Some(&(top_line, top_level)) = heading_stack.last() {
                    if top_level >= hashes {
                        heading_stack.pop();
                        let end_line = (*last_non_blank_line).min(line_idx.saturating_sub(1));
                        if end_line > top_line {
                            ranges.push(FoldingRange::new(
                                top_line,
                                end_line,
                                FoldingRangeKind::Region,
                            ));
                        }
                    } else {
                        break;
                    }
                }
                heading_stack.push((line_idx, hashes));
            }
        }

        *last_non_blank_line = line_idx;
    }
}

#[inline]
fn feed_indentation_line(
    line_idx: usize,
    line: &str,
    stack: &mut Vec<(usize, usize)>,
    last_non_blank_line: &mut usize,
    ranges: &mut Vec<FoldingRange>,
) {
    if let Some(cur_indent) = leading_indent(line) {
        while let Some(&(top_line, top_indent)) = stack.last() {
            if cur_indent <= top_indent {
                stack.pop();
                if *last_non_blank_line > top_line {
                    ranges.push(FoldingRange::new(
                        top_line,
                        *last_non_blank_line,
                        FoldingRangeKind::Indentation,
                    ));
                }
            } else {
                break;
            }
        }
        stack.push((line_idx, cur_indent));
        *last_non_blank_line = line_idx;
    }
}

fn is_import_line(trimmed: &str, lang: &str) -> bool {
    match lang {
        "rust" | "rs" => {
            trimmed.starts_with("use ")
                || trimmed.starts_with("pub use ")
                || trimmed.starts_with("pub(crate) use ")
                || trimmed.starts_with("extern crate ")
        }
        "python" | "py" => trimmed.starts_with("import ") || trimmed.starts_with("from "),
        "javascript" | "typescript" | "js" | "ts" | "javascriptreact" | "typescriptreact" => {
            trimmed.starts_with("import ") || trimmed.starts_with("import{")
        }
        "c" | "cpp" | "c++" => trimmed.starts_with("#include "),
        "go" | "java" | "kotlin" | "swift" => trimmed.starts_with("import "),
        "csharp" | "cs" => trimmed.starts_with("using "),
        _ => false,
    }
}

fn is_single_line_comment(trimmed: &str, lang: &str) -> bool {
    match lang {
        "python" | "py" | "yaml" | "yml" | "toml" | "shellscript" | "sh" | "bash" => {
            trimmed.starts_with('#')
                && !trimmed.starts_with("#region")
                && !trimmed.starts_with("#endregion")
                && !trimmed.starts_with("# region")
                && !trimmed.starts_with("# endregion")
        }
        "sql" | "lua" | "haskell" => trimmed.starts_with("--"),
        _ => {
            trimmed.starts_with("//")
                && !trimmed[2..].trim_start().starts_with("#region")
                && !trimmed[2..].trim_start().starts_with("#endregion")
                && !trimmed[2..].trim_start().starts_with("region ")
                && !trimmed[2..].trim_start().starts_with("endregion")
                && trimmed[2..].trim() != "region"
        }
    }
}

fn leading_indent(line: &str) -> Option<usize> {
    let mut indent = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => indent += 1,
            '\t' => indent += 4,
            _ => return Some(indent),
        }
    }
    None
}

fn detect_indentation_ranges(buf: &PieceTable) -> Vec<FoldingRange> {
    let mut ranges = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut last_non_blank_line = 0usize;

    buf.for_each_line(|line_idx, line| {
        feed_indentation_line(
            line_idx,
            line,
            &mut stack,
            &mut last_non_blank_line,
            &mut ranges,
        );
    });

    while let Some((top_line, _)) = stack.pop() {
        if last_non_blank_line > top_line {
            ranges.push(FoldingRange::new(
                top_line,
                last_non_blank_line,
                FoldingRangeKind::Indentation,
            ));
        }
    }

    ranges
}

fn is_single_line_char_literal(bytes: &[u8], quote_idx: usize) -> Option<usize> {
    let n = bytes.len();
    if quote_idx + 2 >= n {
        return None;
    }
    if bytes[quote_idx + 1] == b'\\' {
        let mut i = quote_idx + 2;
        if i < n {
            i += 1;
        }
        while i < n && i <= quote_idx + 12 {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            if matches!(bytes[i], b';' | b'{' | b'}' | b'(' | b')') {
                return None;
            }
            i += 1;
        }
        None
    } else {
        let rest = std::str::from_utf8(&bytes[quote_idx + 1..]).ok()?;
        let mut chars = rest.chars();
        let ch = chars.next()?;
        if ch == '\'' {
            return None;
        }
        let next_ch = chars.next()?;
        if next_ch == '\'' {
            Some(quote_idx + 1 + ch.len_utf8() + 1)
        } else {
            None
        }
    }
}

fn is_rust_ident_boundary(prev_byte: u8) -> bool {
    !prev_byte.is_ascii_alphanumeric() && prev_byte != b'_' && prev_byte < 0x80
}

struct BraceScanState {
    is_rust: bool,
    track_brackets: bool,
    allow_backtick_template: bool,
    allow_single_quote_string: bool,
    allow_multiline_double_quote: bool,
    in_block_comment_start: Option<usize>,
    in_string: Option<char>,
    in_raw_string: Option<usize>,
    brace_stack: Vec<(usize, char)>,
    region_stack: Vec<usize>,
    pending_closes: Vec<(usize, usize)>,
}

impl BraceScanState {
    fn new(lang: &str) -> Self {
        let is_rust = matches!(lang, "rust" | "rs");
        let is_js_ts = matches!(
            lang,
            "javascript" | "typescript" | "js" | "ts" | "javascriptreact" | "typescriptreact"
        );
        Self {
            is_rust,
            track_brackets: matches!(lang, "json" | "jsonc"),
            allow_backtick_template: is_js_ts,
            allow_single_quote_string: is_js_ts,
            allow_multiline_double_quote: is_rust,
            in_block_comment_start: None,
            in_string: None,
            in_raw_string: None,
            brace_stack: Vec::new(),
            region_stack: Vec::new(),
            pending_closes: Vec::new(),
        }
    }

    #[inline]
    fn feed_line(&mut self, line_idx: usize, line: &str, ranges: &mut Vec<FoldingRange>) {
        let trimmed = line.trim_start();
        if self.in_block_comment_start.is_none()
            && self.in_string.is_none()
            && self.in_raw_string.is_none()
            && trimmed.starts_with("//")
        {
            let comment_body = trimmed[2..].trim_start();
            if comment_body.starts_with("#region")
                || comment_body.starts_with("region ")
                || comment_body == "region"
            {
                self.region_stack.push(line_idx);
            } else if comment_body.starts_with("#endregion")
                || comment_body.starts_with("endregion")
            {
                if let Some(start) = self.region_stack.pop() {
                    if line_idx > start {
                        ranges.push(FoldingRange::new(start, line_idx, FoldingRangeKind::Region));
                    }
                }
            }
        }

        if let Some(q) = self.in_string {
            let keep_multiline = q == '`' || (q == '"' && self.allow_multiline_double_quote);
            if !keep_multiline {
                self.in_string = None;
            }
        }

        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut escaped = false;
        self.pending_closes.clear();

        while i < bytes.len() {
            if let Some(comment_start) = self.in_block_comment_start {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    if line_idx > comment_start {
                        ranges.push(FoldingRange::new(
                            comment_start,
                            line_idx,
                            FoldingRangeKind::Comment,
                        ));
                    }
                    self.in_block_comment_start = None;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(hashes) = self.in_raw_string {
                if bytes[i] == b'"'
                    && i + 1 + hashes <= bytes.len()
                    && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
                {
                    self.in_raw_string = None;
                    i += 1 + hashes;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(q) = self.in_string {
                if escaped {
                    escaped = false;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'\\' {
                    escaped = true;
                    i += 1;
                    continue;
                }
                if bytes[i] == q as u8 {
                    self.in_string = None;
                }
                i += 1;
                continue;
            }

            if bytes[i] == b'/' && i + 1 < bytes.len() {
                if bytes[i + 1] == b'/' {
                    break;
                }
                if bytes[i + 1] == b'*' {
                    self.in_block_comment_start = Some(line_idx);
                    i += 2;
                    continue;
                }
            }

            if self.is_rust {
                let r_pos = if bytes[i] == b'r'
                    && (i == 0 || is_rust_ident_boundary(bytes[i - 1]))
                {
                    Some(i)
                } else if (bytes[i] == b'b' || bytes[i] == b'c')
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'r'
                    && (i == 0 || is_rust_ident_boundary(bytes[i - 1]))
                {
                    Some(i + 1)
                } else {
                    None
                };
                if let Some(rp) = r_pos {
                    let mut j = rp + 1;
                    while j < bytes.len() && bytes[j] == b'#' {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        let hashes = j - (rp + 1);
                        self.in_raw_string = Some(hashes);
                        i = j + 1;
                        continue;
                    }
                }
            }

            if bytes[i] == b'"' {
                self.in_string = Some('"');
                i += 1;
                continue;
            }

            if bytes[i] == b'`' && self.allow_backtick_template {
                self.in_string = Some('`');
                i += 1;
                continue;
            }

            if bytes[i] == b'\'' {
                if self.allow_single_quote_string {
                    self.in_string = Some('\'');
                    i += 1;
                    continue;
                } else if let Some(next_i) = is_single_line_char_literal(bytes, i) {
                    i = next_i;
                    continue;
                } else {
                    i += 1;
                    continue;
                }
            }

            if bytes[i] == b'{' || (self.track_brackets && bytes[i] == b'[') {
                self.brace_stack.push((line_idx, bytes[i] as char));
            } else if bytes[i] == b'}' || (self.track_brackets && bytes[i] == b']') {
                let expected = if bytes[i] == b'}' { '{' } else { '[' };
                if let Some(pos) = self.brace_stack.iter().rposition(|&(_, c)| c == expected) {
                    let (open_line, _) = self.brace_stack.remove(pos);
                    if line_idx > open_line {
                        self.pending_closes.push((open_line, line_idx));
                    }
                }
            }

            i += 1;
        }

        if !self.pending_closes.is_empty() {
            let line_opened_new_block =
                self.brace_stack.last().is_some_and(|&(l, _)| l == line_idx);
            for &(open_line, close_line) in &self.pending_closes {
                let end_line = if line_opened_new_block {
                    close_line - 1
                } else {
                    close_line
                };
                if end_line > open_line {
                    ranges.push(FoldingRange::new(
                        open_line,
                        end_line,
                        FoldingRangeKind::Brace,
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_folding_brace_and_else_and_block_comments() {
        let src = "\
fn demo<'a>(x: &'a str) {
    let s = \"not { a } fold\";
    // neither { this }
    if x.is_empty() {
        println!(\"empty\");
    } else {
        println!(\"{}\", x);
    }
    /* multi
       line
       comment */
}";
        let buf = PieceTable::from_str(src);
        let mut model = FoldingModel::new();
        model.compute_from_buffer(&buf, Some("rust"));

        assert!(model.is_foldable(0));
        assert_eq!(model.range_at(0).unwrap().end_line, 11);
        assert!(model.is_foldable(3));
        assert_eq!(model.range_at(3).unwrap().end_line, 4);
        assert!(model.is_foldable(5));
        assert_eq!(model.range_at(5).unwrap().end_line, 7);
        assert!(model.is_foldable(8));
        let comment_range = model.range_at(8).unwrap();
        assert_eq!(comment_range.end_line, 10);
        assert_eq!(comment_range.kind, FoldingRangeKind::Comment);

        assert!(!model.is_foldable(1));
        assert!(!model.is_foldable(2));
    }

    #[test]
    fn test_folding_python_indentation_and_markdown() {
        let py = "\
def outer():
    if True:
        x = 1

    return x

def second():
    pass";
        let py_buf = PieceTable::from_str(py);
        let mut py_model = FoldingModel::new();
        py_model.compute_from_buffer(&py_buf, Some("python"));
        assert!(py_model.is_foldable(0));
        assert_eq!(py_model.range_at(0).unwrap().end_line, 4);
        assert!(py_model.is_foldable(1));
        assert_eq!(py_model.range_at(1).unwrap().end_line, 2);
        assert!(py_model.is_foldable(6));
        assert_eq!(py_model.range_at(6).unwrap().end_line, 7);

        let md = "\
# Title
intro
## Sub
```rust
fn a() {}
```
# Next
end";
        let md_buf = PieceTable::from_str(md);
        let mut md_model = FoldingModel::new();
        md_model.compute_from_buffer(&md_buf, Some("markdown"));
        assert!(md_model.is_foldable(0));
        assert_eq!(md_model.range_at(0).unwrap().end_line, 5);
        assert!(md_model.is_foldable(2));
        assert_eq!(md_model.range_at(2).unwrap().end_line, 5);
        assert!(md_model.is_foldable(3));
        assert_eq!(md_model.range_at(3).unwrap().end_line, 5);
        assert!(md_model.is_foldable(6));
        assert_eq!(md_model.range_at(6).unwrap().end_line, 7);
    }

    #[test]
    fn test_folding_collapse_visibility_and_navigation() {
        let src = "fn a() {\n    let x = 1;\n    if true {\n        let y = 2;\n    }\n}\nfn b() {}";
        let buf = PieceTable::from_str(src);
        let line_count = buf.line_count();
        let mut model = FoldingModel::new();
        model.compute_from_buffer(&buf, Some("rust"));

        assert_eq!(model.visible_line_count(line_count), 7);
        assert_eq!(model.toggle_fold(2), Some(true));
        assert!(model.is_line_hidden(3));
        assert!(model.is_line_hidden(4));
        assert!(!model.is_line_hidden(2));
        assert!(!model.is_line_hidden(5));
        assert_eq!(model.visible_lines(line_count), vec![0, 1, 2, 5, 6]);
        assert_eq!(model.next_visible_line(2, line_count), Some(5));
        assert_eq!(model.prev_visible_line(5), Some(2));
        assert_eq!(model.buffer_line_to_visible_index(5, line_count), Some(3));
        assert_eq!(model.buffer_line_to_visible_index(3, line_count), None);
        assert_eq!(model.visible_index_to_buffer_line(3, line_count), Some(5));

        assert!(model.fold(0));
        assert!(model.is_collapsed(2));
        assert_eq!(model.visible_lines(line_count), vec![0, 6]);

        assert!(model.unfold(0));
        assert_eq!(model.visible_lines(line_count), vec![0, 1, 2, 5, 6]);

        assert!(model.unfold_containing(3));
        assert_eq!(model.visible_line_count(line_count), 7);
    }

    #[test]
    fn test_folding_manual_ranges_and_adjust_for_edit() {
        let mut buf = PieceTable::from_str("line 0\nline 1\nline 2\nline 3\n");
        let mut model = FoldingModel::new();
        model.compute_from_buffer(&buf, Some("plaintext"));
        model.add_range(FoldingRange::new(1, 3, FoldingRangeKind::Region));
        assert!(model.fold(1));

        buf.insert(0, "inserted\n");
        model.adjust_for_edit(0, 1, &buf, Some("plaintext"));
        assert!(!model.is_collapsed(1));
        assert!(model.is_collapsed(2));
        assert!(model.is_line_hidden(3));
        assert!(model.is_line_hidden(4));

        model.clear_manual_ranges();
        model.recompute(&buf, Some("plaintext"));
        assert!(!model.is_foldable(2));
    }

    #[test]
    fn test_folding_rust_raw_strings_multiline_strings_and_adjacent_else() {
        let raw_src = "\
fn f() {
    let a = r\"hello { \\\";
    let b = r#\" { \" } \"#;
    let c = r##\"
        { \"# }
    \"##;
    let r#match = 1;
    for x in [1] {
        let _ = x;
    }
    return;
}";
        let raw_buf = PieceTable::from_str(raw_src);
        let mut raw_model = FoldingModel::new();
        raw_model.compute_from_buffer(&raw_buf, Some("rust"));
        assert_eq!(raw_model.range_at(0).unwrap().end_line, 11);
        assert!(!raw_model.is_foldable(1));
        assert!(!raw_model.is_foldable(2));
        assert!(!raw_model.is_foldable(3));
        assert_eq!(raw_model.range_at(7).unwrap().end_line, 9);

        let ml_src = "\
fn g() {
    let s = \"hello {
}\";
    let y = 1;
}";
        let ml_buf = PieceTable::from_str(ml_src);
        let mut ml_model = FoldingModel::new();
        ml_model.compute_from_buffer(&ml_buf, Some("rust"));
        assert_eq!(ml_model.range_at(0).unwrap().end_line, 4);
        assert!(!ml_model.is_foldable(1));

        let else_src = "\
if a {
} else {
    b();
}";
        let else_buf = PieceTable::from_str(else_src);
        let mut else_model = FoldingModel::new();
        else_model.compute_from_buffer(&else_buf, Some("rust"));
        assert!(!else_model.is_foldable(0));
        assert!(else_model.is_foldable(1));
        assert_eq!(else_model.range_at(1).unwrap().end_line, 3);
        else_model.fold_all();
        assert!(!else_model.is_line_hidden(0));
        assert!(!else_model.is_line_hidden(1));
        assert!(else_model.is_line_hidden(2));
        assert!(else_model.is_line_hidden(3));
    }

    #[test]
    fn test_folding_lsp_ranges_levels_1_to_7_kinds_and_persistence() {
        let src = "\
use std::fmt;
use std::io;
use std::path::Path;

// doc 1
// doc 2
// doc 3

// #region Helpers
mod l1 {
    fn l2() {
        if true {
            for _ in 0..1 {
                while false {
                    loop {
                        if true {
                            let deep = 7;
                        }
                    }
                }
            }
        }
    }
}
// #endregion
";
        let buf = PieceTable::from_str(src);
        let mut model = FoldingModel::new();
        model.compute_from_buffer(&buf, Some("rust"));

        // Fold Imports, Comments, Regions
        assert!(model.fold_all_imports() >= 1);
        assert!(model.is_collapsed(0));
        assert!(model.fold_all_comments() >= 1);
        assert!(model.is_collapsed(4));
        assert!(model.fold_all_regions() >= 1);
        assert!(model.is_collapsed(8));
        assert!(model.unfold_all_regions() >= 1);
        assert!(!model.is_collapsed(8));

        // Fold Levels 1..=7
        model.unfold_all();
        for level in 1..=7 {
            let count = model.fold_level(level);
            assert!(count >= 1, "expected at least 1 foldable range at level {level}");
        }

        // Manual fold + JSON persistence roundtrip
        model.unfold_all();
        assert!(model.create_manual_fold(1, 2));
        model.fold(0);
        let json = model.to_persistent_json().expect("serialize");

        let mut restored = FoldingModel::new();
        restored.compute_from_buffer(&buf, Some("rust"));
        restored
            .restore_from_persistent_json(&json, buf.line_count())
            .expect("restore");
        assert!(restored.is_collapsed(0));
        assert!(restored.is_collapsed(1));
        assert!(restored.remove_manual_fold(1));
        assert!(!restored.is_collapsed(1));

        // LSP textDocument/foldingRange override
        restored.set_lsp_ranges(
            vec![
                LspFoldingRange {
                    start_line: 0,
                    start_character: None,
                    end_line: 2,
                    end_character: None,
                    kind: Some("imports".into()),
                    collapsed_text: None,
                },
                LspFoldingRange {
                    start_line: 9,
                    start_character: None,
                    end_line: 23,
                    end_character: None,
                    kind: None,
                    collapsed_text: None,
                },
            ],
            buf.line_count(),
        );
        assert_eq!(restored.ranges().len(), 2);
        assert!(restored.is_collapsed(0));
        assert_eq!(restored.range_at(0).unwrap().kind, FoldingRangeKind::Imports);
    }

    #[test]
    fn test_toggle_fold_recursively_single_and_multi_cursor() {
        let mut model = FoldingModel::new();
        model.add_range(FoldingRange::new(0, 8, FoldingRangeKind::Brace));
        model.add_range(FoldingRange::new(1, 3, FoldingRangeKind::Brace));
        model.add_range(FoldingRange::new(4, 6, FoldingRangeKind::Brace));
        model.add_range(FoldingRange::new(10, 12, FoldingRangeKind::Brace));

        // Cursor inside outer (line 7, outside inner blocks) folds outer + both nested children.
        assert_eq!(model.toggle_fold_recursively(7), 3);
        assert!(model.is_collapsed(0));
        assert!(model.is_collapsed(1));
        assert!(model.is_collapsed(4));
        assert!(!model.is_collapsed(10));

        // Calling again on outer header unfolds outer + both nested children.
        assert_eq!(model.toggle_fold_recursively(0), 3);
        assert!(!model.is_collapsed(0));
        assert!(!model.is_collapsed(1));
        assert!(!model.is_collapsed(4));

        // Duplicate cursors in same region + nested child cursor deduplicate cleanly.
        assert_eq!(model.toggle_fold_recursively_at_lines(&[0, 2, 7, 11]), 4);
        assert!(model.is_collapsed(0));
        assert!(model.is_collapsed(1));
        assert!(model.is_collapsed(4));
        assert!(model.is_collapsed(10));

        // Mixed state: unfold line 10, keep line 0 collapsed -> each flips independently.
        model.unfold(10);
        assert_eq!(model.toggle_fold_recursively_at_lines(&[0, 10]), 4);
        assert!(!model.is_collapsed(0));
        assert!(!model.is_collapsed(1));
        assert!(!model.is_collapsed(4));
        assert!(model.is_collapsed(10));

        // Line outside any foldable region is a no-op.
        assert_eq!(model.toggle_fold_recursively(9), 0);
    }

    #[test]
    fn test_fold_and_unfold_all_except() {
        let mut model = FoldingModel::new();
        model.add_range(FoldingRange::new(0, 7, FoldingRangeKind::Brace)); // outer
        model.add_range(FoldingRange::new(1, 3, FoldingRangeKind::Brace)); // inner a
        model.add_range(FoldingRange::new(4, 6, FoldingRangeKind::Brace)); // inner b
        model.add_range(FoldingRange::new(9, 12, FoldingRangeKind::Brace)); // other

        // Cursor at line 2 keeps outer (ancestor) and inner a unfolded; folds inner b and other.
        assert_eq!(model.fold_all_except(&[(2, 2)]), 2);
        assert!(!model.is_collapsed(0));
        assert!(!model.is_collapsed(1));
        assert!(model.is_collapsed(4));
        assert!(model.is_collapsed(9));

        // Unfold all except inner b (cursor on line 4): keeps inner b folded, unfolds other.
        model.fold(1);
        assert_eq!(model.unfold_all_except(&[(4, 4)]), 2);
        assert!(!model.is_collapsed(0));
        assert!(!model.is_collapsed(1));
        assert!(model.is_collapsed(4));
        assert!(!model.is_collapsed(9));

        // When outer is collapsed and cursor is on outer header (line 0), nested folds hidden
        // inside outer stay collapsed while unrelated regions unfold.
        model.fold_all();
        assert_eq!(model.unfold_all_except(&[(0, 0)]), 1);
        assert!(model.is_collapsed(0));
        assert!(model.is_collapsed(1));
        assert!(model.is_collapsed(4));
        assert!(!model.is_collapsed(9));

        // Multi-cursor: keep inner a and other unfolded while folding inner b.
        model.unfold_all();
        assert_eq!(model.fold_all_except(&[(2, 2), (10, 10)]), 1);
        assert!(!model.is_collapsed(0));
        assert!(!model.is_collapsed(1));
        assert!(model.is_collapsed(4));
        assert!(!model.is_collapsed(9));

        // Multi-line selection spanning outer excludes outer + both children; folds only other.
        model.unfold_all();
        assert_eq!(model.fold_all_except(&[(0, 7)]), 1);
        assert!(!model.is_collapsed(0));
        assert!(!model.is_collapsed(1));
        assert!(!model.is_collapsed(4));
        assert!(model.is_collapsed(9));

        // Cursor outside all regions folds / unfolds everything.
        model.unfold_all();
        assert_eq!(model.fold_all_except(&[(8, 8)]), 4);
        assert_eq!(model.unfold_all_except(&[(8, 8)]), 4);
        assert!(!model.has_collapsed());
    }
}
