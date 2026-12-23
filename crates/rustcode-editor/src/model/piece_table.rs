//! Piece Table text buffer mirroring VS Code's Piece Table / Piece Tree.
//!
//! Provides O(log n) insertions, deletions, line queries, and offset-to-position mapping.
//! Backed by an original immutable buffer, an append-only add buffer, and a balanced piece tree.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

static NEXT_PIECE_TABLE_REVISION: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_piece_table_revision() -> u64 {
    NEXT_PIECE_TABLE_REVISION.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceSource {
    Original,
    Add,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub source: PieceSource,
    pub start: usize,
    pub length: usize,
    pub line_feeds: usize,
}

impl Piece {
    pub fn new(source: PieceSource, start: usize, length: usize, line_feeds: usize) -> Self {
        Self {
            source,
            start,
            length,
            line_feeds,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub piece: Piece,
    pub height: i32,
    pub subtree_length: usize,
    pub subtree_line_feeds: usize,
    pub left: Option<Box<Node>>,
    pub right: Option<Box<Node>>,
}

impl Node {
    pub fn new(piece: Piece) -> Self {
        let length = piece.length;
        let line_feeds = piece.line_feeds;
        Self {
            piece,
            height: 1,
            subtree_length: length,
            subtree_line_feeds: line_feeds,
            left: None,
            right: None,
        }
    }

    fn height(node: &Option<Box<Node>>) -> i32 {
        node.as_ref().map_or(0, |n| n.height)
    }

    fn subtree_length(node: &Option<Box<Node>>) -> usize {
        node.as_ref().map_or(0, |n| n.subtree_length)
    }

    fn subtree_line_feeds(node: &Option<Box<Node>>) -> usize {
        node.as_ref().map_or(0, |n| n.subtree_line_feeds)
    }

    pub fn update(&mut self) {
        let hl = Self::height(&self.left);
        let hr = Self::height(&self.right);
        self.height = 1 + std::cmp::max(hl, hr);
        self.subtree_length = Self::subtree_length(&self.left) + self.piece.length + Self::subtree_length(&self.right);
        self.subtree_line_feeds = Self::subtree_line_feeds(&self.left) + self.piece.line_feeds + Self::subtree_line_feeds(&self.right);
    }
}

/// The PieceTable text buffer backed by an O(log n) AVL Piece Tree and sorted LF indices.
pub struct PieceTable {
    original: String,
    add_buffer: String,
    orig_lf_offsets: Vec<usize>,
    add_lf_offsets: Vec<usize>,
    root: Option<Box<Node>>,
    revision: u64,
}

impl Default for PieceTable {
    fn default() -> Self {
        Self::new()
    }
}

fn collect_lf_byte_offsets(s: &str, base: usize, out: &mut Vec<usize>) {
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' {
            out.push(base + idx);
        }
    }
}

impl Node {
    fn balance_factor(&self) -> i32 {
        Self::height(&self.left) - Self::height(&self.right)
    }

    fn rotate_left(mut node: Box<Node>) -> Box<Node> {
        let mut right = node.right.take().expect("rotate_left requires right child");
        node.right = right.left.take();
        node.update();
        right.left = Some(node);
        right.update();
        right
    }

    fn rotate_right(mut node: Box<Node>) -> Box<Node> {
        let mut left = node.left.take().expect("rotate_right requires left child");
        node.left = left.right.take();
        node.update();
        left.right = Some(node);
        left.update();
        left
    }

    fn rebalance(mut node: Box<Node>) -> Box<Node> {
        node.update();
        let bf = node.balance_factor();
        if bf > 1 {
            if let Some(left) = node.left.take() {
                if left.balance_factor() < 0 {
                    node.left = Some(Self::rotate_left(left));
                } else {
                    node.left = Some(left);
                }
            }
            return Self::rotate_right(node);
        }
        if bf < -1 {
            if let Some(right) = node.right.take() {
                if right.balance_factor() > 0 {
                    node.right = Some(Self::rotate_right(right));
                } else {
                    node.right = Some(right);
                }
            }
            return Self::rotate_left(node);
        }
        node
    }

    fn join_avl(
        left: Option<Box<Node>>,
        mut mid: Box<Node>,
        right: Option<Box<Node>>,
    ) -> Box<Node> {
        let hl = Self::height(&left);
        let hr = Self::height(&right);
        if hl > hr + 1 {
            let mut l = left.expect("left height > right height + 1");
            let l_right = l.right.take();
            l.right = Some(Self::join_avl(l_right, mid, right));
            Self::rebalance(l)
        } else if hr > hl + 1 {
            let mut r = right.expect("right height > left height + 1");
            let r_left = r.left.take();
            r.left = Some(Self::join_avl(left, mid, r_left));
            Self::rebalance(r)
        } else {
            mid.left = left;
            mid.right = right;
            mid.update();
            mid
        }
    }

    fn pop_max(mut node: Box<Node>) -> (Option<Box<Node>>, Box<Node>) {
        if let Some(right) = node.right.take() {
            let (new_right, max_node) = Self::pop_max(right);
            node.right = new_right;
            (Some(Self::rebalance(node)), max_node)
        } else {
            let left = node.left.take();
            node.update();
            (left, node)
        }
    }

    fn pop_min(mut node: Box<Node>) -> (Option<Box<Node>>, Box<Node>) {
        if let Some(left) = node.left.take() {
            let (new_left, min_node) = Self::pop_min(left);
            node.left = new_left;
            (Some(Self::rebalance(node)), min_node)
        } else {
            let right = node.right.take();
            node.update();
            (right, node)
        }
    }

    fn first_byte(&self, orig: &str, add: &str) -> Option<u8> {
        let mut cur = self;
        while let Some(left) = cur.left.as_deref() {
            cur = left;
        }
        if cur.piece.length == 0 {
            return None;
        }
        let bytes = match cur.piece.source {
            PieceSource::Original => orig.as_bytes(),
            PieceSource::Add => add.as_bytes(),
        };
        bytes.get(cur.piece.start).copied()
    }

    fn last_byte(&self, orig: &str, add: &str) -> Option<u8> {
        let mut cur = self;
        while let Some(right) = cur.right.as_deref() {
            cur = right;
        }
        if cur.piece.length == 0 {
            return None;
        }
        let bytes = match cur.piece.source {
            PieceSource::Original => orig.as_bytes(),
            PieceSource::Add => add.as_bytes(),
        };
        bytes.get(cur.piece.start + cur.piece.length - 1).copied()
    }

    fn pop_rightmost_byte(
        node: Option<Box<Node>>,
        orig: &str,
        add: &str,
    ) -> (Option<Box<Node>>, Option<u8>) {
        let Some(mut cur) = node else {
            return (None, None);
        };
        if let Some(right) = cur.right.take() {
            let (new_right, popped) = Self::pop_rightmost_byte(Some(right), orig, add);
            cur.right = new_right;
            (Some(Self::rebalance(cur)), popped)
        } else {
            if cur.piece.length == 0 {
                let left = cur.left.take();
                return (left, None);
            }
            let bytes = match cur.piece.source {
                PieceSource::Original => orig.as_bytes(),
                PieceSource::Add => add.as_bytes(),
            };
            let b = bytes[cur.piece.start + cur.piece.length - 1];
            if cur.piece.length == 1 {
                let (rest, _) = Self::pop_max(cur);
                (rest, Some(b))
            } else {
                cur.piece.length -= 1;
                if b == b'\n' {
                    cur.piece.line_feeds = cur.piece.line_feeds.saturating_sub(1);
                }
                cur.update();
                (Some(cur), Some(b))
            }
        }
    }

    fn pop_leftmost_byte(
        node: Option<Box<Node>>,
        orig: &str,
        add: &str,
    ) -> (Option<Box<Node>>, Option<u8>) {
        let Some(mut cur) = node else {
            return (None, None);
        };
        if let Some(left) = cur.left.take() {
            let (new_left, popped) = Self::pop_leftmost_byte(Some(left), orig, add);
            cur.left = new_left;
            (Some(Self::rebalance(cur)), popped)
        } else {
            if cur.piece.length == 0 {
                let right = cur.right.take();
                return (right, None);
            }
            let bytes = match cur.piece.source {
                PieceSource::Original => orig.as_bytes(),
                PieceSource::Add => add.as_bytes(),
            };
            let b = bytes[cur.piece.start];
            if cur.piece.length == 1 {
                let (rest, _) = Self::pop_min(cur);
                (rest, Some(b))
            } else {
                cur.piece.start += 1;
                cur.piece.length -= 1;
                if b == b'\n' {
                    cur.piece.line_feeds = cur.piece.line_feeds.saturating_sub(1);
                }
                cur.update();
                (Some(cur), Some(b))
            }
        }
    }

    fn concat_avl(left: Option<Box<Node>>, right: Option<Box<Node>>) -> Option<Box<Node>> {
        match (left, right) {
            (None, r) => r,
            (l, None) => l,
            (Some(l), Some(r)) => {
                let (rest_left, mid) = Self::pop_max(l);
                Some(Self::join_avl(rest_left, mid, Some(r)))
            }
        }
    }

    fn try_append_rightmost_add(
        node: &mut Box<Node>,
        expected_start: usize,
        extra_len: usize,
        extra_lf: usize,
    ) -> bool {
        let appended = if let Some(right) = node.right.as_mut() {
            Self::try_append_rightmost_add(right, expected_start, extra_len, extra_lf)
        } else if node.piece.source == PieceSource::Add
            && node.piece.start + node.piece.length == expected_start
        {
            node.piece.length += extra_len;
            node.piece.line_feeds += extra_lf;
            true
        } else {
            false
        };
        if appended {
            node.update();
        }
        appended
    }
}

impl PieceTable {
    /// Create an empty piece table.
    pub fn new() -> Self {
        Self {
            original: String::new(),
            add_buffer: String::new(),
            orig_lf_offsets: Vec::new(),
            add_lf_offsets: Vec::new(),
            root: None,
            revision: next_piece_table_revision(),
        }
    }

    /// Create a piece table initialized with content in O(n) single pass.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(content: &str) -> Self {
        let len = content.len();
        let mut orig_lf_offsets = Vec::with_capacity(len / 32 + 1);
        collect_lf_byte_offsets(content, 0, &mut orig_lf_offsets);
        let lf = orig_lf_offsets.len();
        let mut table = Self {
            original: content.to_string(),
            add_buffer: String::new(),
            orig_lf_offsets,
            add_lf_offsets: Vec::new(),
            root: None,
            revision: next_piece_table_revision(),
        };
        if len > 0 {
            table.root = Some(Box::new(Node::new(Piece::new(
                PieceSource::Original,
                0,
                len,
                lf,
            ))));
        }
        table
    }

    /// Monotonically increasing content revision bumped on every mutation.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn tree_height(&self) -> usize {
        Node::height(&self.root).max(0) as usize
    }

    pub fn piece_count(&self) -> usize {
        fn count(n: &Option<Box<Node>>) -> usize {
            n.as_ref()
                .map_or(0, |x| 1 + count(&x.left) + count(&x.right))
        }
        count(&self.root)
    }

    /// Returns the total character length (in bytes) of the buffer in O(1).
    pub fn len(&self) -> usize {
        Node::subtree_length(&self.root)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the total number of lines in the buffer (1-indexed count) in O(1).
    pub fn line_count(&self) -> usize {
        Node::subtree_line_feeds(&self.root) + 1
    }

    /// O(log L) line feed count inside a slice using sorted LF byte indices.
    fn count_lf_in_slice(&self, source: PieceSource, start: usize, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        let offs = match source {
            PieceSource::Original => &self.orig_lf_offsets,
            PieceSource::Add => &self.add_lf_offsets,
        };
        let end = start + len;
        let lo = offs.partition_point(|&o| o < start);
        let hi = offs.partition_point(|&o| o < end);
        hi - lo
    }

    /// O(log L) relative offset within `[start..]` of the 0-indexed `k`-th line feed.
    fn nth_lf_in_slice(&self, source: PieceSource, start: usize, k: usize) -> Option<usize> {
        let offs = match source {
            PieceSource::Original => &self.orig_lf_offsets,
            PieceSource::Add => &self.add_lf_offsets,
        };
        let lo = offs.partition_point(|&o| o < start);
        offs.get(lo + k).map(|&o| o - start)
    }

    /// O(log n + log L) split of an AVL subtree into `(left [0..offset), right [offset..])`.
    fn split_by_offset(
        &self,
        node: Option<Box<Node>>,
        offset: usize,
    ) -> (Option<Box<Node>>, Option<Box<Node>>) {
        let Some(mut cur) = node else {
            return (None, None);
        };
        if offset == 0 {
            return (None, Some(cur));
        }
        if offset >= cur.subtree_length {
            return (Some(cur), None);
        }

        let left_len = Node::subtree_length(&cur.left);
        if offset <= left_len {
            let cur_left = cur.left.take();
            let cur_right = cur.right.take();
            let (l1, l2) = self.split_by_offset(cur_left, offset);
            let right_tree = Node::join_avl(l2, cur, cur_right);
            (l1, Some(right_tree))
        } else if offset >= left_len + cur.piece.length {
            let cur_left = cur.left.take();
            let cur_right = cur.right.take();
            let (r1, r2) = self.split_by_offset(cur_right, offset - left_len - cur.piece.length);
            let left_tree = Node::join_avl(cur_left, cur, r1);
            (Some(left_tree), r2)
        } else {
            let split_at = offset - left_len;
            let p = cur.piece;
            let left_lf = self.count_lf_in_slice(p.source, p.start, split_at);
            let right_lf = p.line_feeds - left_lf;
            let left_node = Box::new(Node::new(Piece::new(p.source, p.start, split_at, left_lf)));
            let right_node = Box::new(Node::new(Piece::new(
                p.source,
                p.start + split_at,
                p.length - split_at,
                right_lf,
            )));
            let left_tree = Node::join_avl(cur.left.take(), left_node, None);
            let right_tree = Node::join_avl(None, right_node, cur.right.take());
            (Some(left_tree), Some(right_tree))
        }
    }

    fn find_piece_at_offset(&self, offset: usize) -> Option<(usize, Piece)> {
        let mut cur = &self.root;
        let mut acc = 0usize;
        while let Some(n) = cur {
            let left_len = Node::subtree_length(&n.left);
            if offset < acc + left_len {
                cur = &n.left;
            } else if offset < acc + left_len + n.piece.length {
                return Some((acc + left_len, n.piece.clone()));
            } else {
                acc += left_len + n.piece.length;
                cur = &n.right;
            }
        }
        None
    }

    /// Align an offset to a valid UTF-8 character boundary in O(log n).
    pub fn floor_char_boundary(&self, offset: usize) -> usize {
        if offset >= self.len() {
            return self.len();
        }
        if let Some((piece_doc_start, piece)) = self.find_piece_at_offset(offset) {
            let rel = offset - piece_doc_start;
            let slice = match piece.source {
                PieceSource::Original => &self.original[piece.start..piece.start + piece.length],
                PieceSource::Add => &self.add_buffer[piece.start..piece.start + piece.length],
            };
            let mut aligned_rel = rel;
            while aligned_rel > 0 && !slice.is_char_boundary(aligned_rel) {
                aligned_rel -= 1;
            }
            return piece_doc_start + aligned_rel;
        }
        self.len()
    }

    /// Return the previous valid UTF-8 character boundary before `offset`.
    pub fn prev_char_boundary(&self, offset: usize) -> usize {
        if offset == 0 {
            return 0;
        }
        let offset = std::cmp::min(offset, self.len());
        self.floor_char_boundary(offset - 1)
    }

    /// Return the next valid UTF-8 character boundary after `offset` in O(log n).
    pub fn next_char_boundary(&self, offset: usize) -> usize {
        if offset >= self.len() {
            return self.len();
        }
        let offset = self.floor_char_boundary(offset);
        if let Some((piece_doc_start, piece)) = self.find_piece_at_offset(offset) {
            let rel = offset - piece_doc_start;
            let slice = match piece.source {
                PieceSource::Original => &self.original[piece.start..piece.start + piece.length],
                PieceSource::Add => &self.add_buffer[piece.start..piece.start + piece.length],
            };
            let mut i = rel + 1;
            while i < slice.len() && !slice.is_char_boundary(i) {
                i += 1;
            }
            return piece_doc_start + i;
        }
        self.len()
    }

    /// Return the previous extended grapheme cluster boundary strictly before `offset`
    /// (or `0` if `offset == 0`).
    pub fn prev_grapheme_boundary(&self, offset: usize) -> usize {
        if offset == 0 || self.is_empty() {
            return 0;
        }
        let offset = self.floor_char_boundary(offset.min(self.len()));
        if offset == 0 {
            return 0;
        }
        let (line_idx, _) = self.offset_to_position(offset);
        if let Some((line_start, line_end)) = self.get_line_offsets(line_idx) {
            if offset > line_start {
                return self.grapheme_boundary_near(line_start, line_end, offset, false);
            }
        }
        if line_idx > 0 {
            if let Some((prev_start, prev_end)) = self.get_line_offsets(line_idx - 1) {
                if prev_end > prev_start {
                    return self.grapheme_boundary_near(prev_start, prev_end, prev_end, false);
                }
                return prev_start;
            }
        }
        self.prev_char_boundary(offset)
    }

    /// Return the next extended grapheme cluster boundary strictly after `offset`
    /// (or `self.len()` if at end of buffer).
    pub fn next_grapheme_boundary(&self, offset: usize) -> usize {
        let total = self.len();
        if offset >= total {
            return total;
        }
        let offset = self.floor_char_boundary(offset);
        let (line_idx, _) = self.offset_to_position(offset);
        if let Some((line_start, line_end)) = self.get_line_offsets(line_idx) {
            if offset < line_end {
                return self
                    .grapheme_boundary_near(line_start, line_end, offset, true)
                    .min(total);
            }
        }
        self.next_char_boundary(offset)
    }

    /// Snap `offset` to the start of the extended grapheme cluster containing it.
    pub fn align_to_grapheme_boundary(&self, offset: usize) -> usize {
        let total = self.len();
        if offset >= total {
            return total;
        }
        let offset = self.floor_char_boundary(offset);
        let (line_idx, _) = self.offset_to_position(offset);
        if let Some((line_start, line_end)) = self.get_line_offsets(line_idx) {
            if offset >= line_start && offset < line_end {
                // The last boundary before the next character is the start of this cluster.
                let next_char = self.next_char_boundary(offset).min(line_end);
                return self.grapheme_boundary_near(line_start, line_end, next_char, false);
            }
        }
        offset
    }

    /// Smallest char boundary at or after `offset`.
    fn ceil_char_boundary(&self, offset: usize) -> usize {
        let floor = self.floor_char_boundary(offset);
        if floor == offset {
            offset
        } else {
            self.next_char_boundary(offset)
        }
    }

    /// The grapheme cluster boundary after (`forward`) or before `offset` within the text
    /// `[lo, hi)`, segmenting the same way as the whole text would but reading only the text
    /// around `offset`, so a cursor move in a very long line costs no more than in a short one.
    fn grapheme_boundary_near(&self, lo: usize, hi: usize, offset: usize, forward: bool) -> usize {
        use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};
        const WINDOW: usize = 1024;
        let len = hi - lo;
        let rel = offset.clamp(lo, hi) - lo;
        let mut cursor = GraphemeCursor::new(rel, len, true);
        // Doc range `[a, b)` widened to char boundaries, as text relative to `lo`.
        let load = |a: usize, b: usize| -> (usize, String) {
            let a = self.floor_char_boundary(lo + a);
            let b = self.ceil_char_boundary(lo + b).min(hi);
            (a - lo, self.get_range(a, b))
        };
        let (mut chunk_start, mut chunk) = if forward {
            load(rel, (rel + WINDOW).min(len))
        } else {
            load(rel.saturating_sub(WINDOW), rel)
        };
        // Pathological inputs (thousands of combining marks) stop after a bounded amount of work
        // and fall back to the nearest character boundary.
        for _ in 0..4096 {
            let step = if forward {
                cursor.next_boundary(&chunk, chunk_start)
            } else {
                cursor.prev_boundary(&chunk, chunk_start)
            };
            match step {
                Ok(Some(b)) => return lo + b,
                Ok(None) => return if forward { hi } else { lo },
                Err(GraphemeIncomplete::NextChunk) => {
                    let next = chunk_start + chunk.len();
                    if next >= len {
                        return hi;
                    }
                    (chunk_start, chunk) = load(next, (next + WINDOW).min(len));
                }
                Err(GraphemeIncomplete::PrevChunk) => {
                    if chunk_start == 0 {
                        return lo;
                    }
                    (chunk_start, chunk) = load(chunk_start.saturating_sub(WINDOW), chunk_start);
                }
                Err(GraphemeIncomplete::PreContext(n)) => {
                    let (ctx_start, ctx) = load(n.saturating_sub(WINDOW), n);
                    cursor.provide_context(&ctx, ctx_start);
                }
                Err(GraphemeIncomplete::InvalidOffset) => break,
            }
        }
        if forward {
            self.next_char_boundary(offset)
        } else {
            self.prev_char_boundary(offset)
        }
    }

    /// Align a start offset so it lies on a UTF-8 char boundary and never splits a `\r\n` pair.
    /// If `offset` points directly to `\n` immediately preceded by `\r`, snaps back to `\r`.
    pub fn align_crlf_start(&self, offset: usize) -> usize {
        let aligned = self.floor_char_boundary(offset.min(self.len()));
        if aligned > 0
            && aligned < self.len()
            && self.get_byte(aligned - 1) == Some(b'\r')
            && self.get_byte(aligned) == Some(b'\n')
        {
            aligned - 1
        } else {
            aligned
        }
    }

    /// Align an end offset so it lies on a UTF-8 char boundary and never splits a `\r\n` pair.
    /// If `offset` points directly to `\n` immediately preceded by `\r`, expands past `\n`.
    pub fn align_crlf_end(&self, offset: usize) -> usize {
        let total = self.len();
        let aligned = self.floor_char_boundary(offset.min(total));
        if aligned > 0
            && aligned < total
            && self.get_byte(aligned - 1) == Some(b'\r')
            && self.get_byte(aligned) == Some(b'\n')
        {
            aligned + 1
        } else {
            aligned
        }
    }

    /// Returns `true` if any two adjacent pieces in the tree split a `\r\n` sequence
    /// (i.e. one piece ends with `\r` and the next piece begins with `\n`).
    pub fn has_split_crlf(&self) -> bool {
        let mut prev_ended_cr = false;
        let mut found_split = false;
        self.visit_pieces_in_range(0, self.len(), |_doc_off, slice| {
            if slice.is_empty() {
                return true;
            }
            if prev_ended_cr && slice.as_bytes()[0] == b'\n' {
                found_split = true;
                return false;
            }
            prev_ended_cr = slice.as_bytes()[slice.len() - 1] == b'\r';
            true
        });
        found_split
    }

    fn align_utf8_start(&self, offset: usize) -> usize {
        let mut pos = std::cmp::min(offset, self.len());
        while pos > 0 && self.get_byte(pos).is_some_and(|b| (b & 0xC0) == 0x80) {
            pos -= 1;
        }
        pos
    }

    fn align_utf8_end(&self, offset: usize) -> usize {
        let total = self.len();
        let mut pos = std::cmp::min(offset, total);
        while pos < total && self.get_byte(pos).is_some_and(|b| (b & 0xC0) == 0x80) {
            pos += 1;
        }
        pos
    }

    /// Insert text at a specific byte offset in O(log n) amortized time with CRLF split protection.
    /// Returns the actual byte offset at which `text` was inserted (aligned to UTF-8 and `\r\n`).
    pub fn insert_aligned(&mut self, offset: usize, text: &str) -> usize {
        let total_len = self.len();
        let target_offset = self.align_crlf_start(std::cmp::min(offset, total_len));
        self.insert_at_resolved(target_offset, text)
    }

    /// Insert text at an exact UTF-8 char-boundary byte offset without shifting out of `\r\n` pairs.
    /// Still stitches any newly-formed `\r` + `\n` piece boundaries so CRLF remains atomic.
    /// Used by `UndoRedoStack` so reverting/replaying recorded edits is an exact inverse.
    pub fn insert_exact(&mut self, offset: usize, text: &str) -> usize {
        let target_offset = self.align_utf8_start(offset);
        self.insert_at_resolved(target_offset, text)
    }

    fn insert_at_resolved(&mut self, target_offset: usize, text: &str) -> usize {
        if text.is_empty() {
            return target_offset;
        }

        let root = self.root.take();
        let (mut left, mut right) = self.split_by_offset(root, target_offset);

        // Keep `\r\n` atomic across piece boundaries when inserting `\n`-prefixed text
        // after a `\r`-suffixed piece or `\r`-suffixed text before a `\n`-prefixed piece.
        let stitch_left_cr = text.as_bytes()[0] == b'\n'
            && left
                .as_deref()
                .and_then(|n| n.last_byte(&self.original, &self.add_buffer))
                == Some(b'\r');
        let stitch_right_lf = text.as_bytes()[text.len() - 1] == b'\r'
            && right
                .as_deref()
                .and_then(|n| n.first_byte(&self.original, &self.add_buffer))
                == Some(b'\n');

        let add_start = self.add_buffer.len();
        let before_lf_len = self.add_lf_offsets.len();

        if stitch_left_cr {
            let (new_left, _) = Node::pop_rightmost_byte(left, &self.original, &self.add_buffer);
            left = new_left;
            self.add_buffer.push('\r');
        }
        collect_lf_byte_offsets(text, self.add_buffer.len(), &mut self.add_lf_offsets);
        self.add_buffer.push_str(text);
        if stitch_right_lf {
            let (new_right, _) = Node::pop_leftmost_byte(right, &self.original, &self.add_buffer);
            right = new_right;
            self.add_lf_offsets.push(self.add_buffer.len());
            self.add_buffer.push('\n');
        }

        let add_len = self.add_buffer.len() - add_start;
        let add_lf = self.add_lf_offsets.len() - before_lf_len;

        let coalesced = !stitch_left_cr
            && left
                .as_mut()
                .is_some_and(|l| Node::try_append_rightmost_add(l, add_start, add_len, add_lf));
        if !coalesced {
            let mid = Box::new(Node::new(Piece::new(
                PieceSource::Add,
                add_start,
                add_len,
                add_lf,
            )));
            left = Some(Node::join_avl(left, mid, None));
        }
        self.root = Node::concat_avl(left, right);
        self.revision = next_piece_table_revision();
        target_offset
    }

    /// Insert text at a specific byte offset in O(log n) amortized time with CRLF split protection.
    pub fn insert(&mut self, offset: usize, text: &str) {
        let _ = self.insert_aligned(offset, text);
    }

    /// Delete `length` bytes starting from `offset` in O(log n + length) time with CRLF split protection.
    /// Returns `(actual_start_offset, deleted_text)`.
    pub fn delete_aligned(&mut self, offset: usize, length: usize) -> (usize, String) {
        let total = self.len();
        if length == 0 || offset >= total {
            return (offset.min(total), String::new());
        }

        let start = self.align_crlf_start(offset);
        let del_end = self.align_crlf_end(std::cmp::min(offset.saturating_add(length), total));
        self.delete_span_resolved(start, del_end)
    }

    /// Delete exact `[offset, offset + length)` bytes (clamped to UTF-8 char boundaries) without
    /// expanding the deletion across adjacent `\r\n` boundaries. Still stitches any `\r` + `\n`
    /// left adjacent across the cut. Used by `UndoRedoStack` so undo/redo of single-byte `\r` or
    /// `\n` edits never swallows the neighboring line-ending byte.
    pub fn delete_exact(&mut self, offset: usize, length: usize) -> (usize, String) {
        let total = self.len();
        if length == 0 || offset >= total {
            return (offset.min(total), String::new());
        }

        let start = self.align_utf8_start(offset);
        let del_end = self.align_utf8_end(std::cmp::min(offset.saturating_add(length), total));
        self.delete_span_resolved(start, del_end)
    }

    fn delete_span_resolved(&mut self, start: usize, del_end: usize) -> (usize, String) {
        if start >= del_end {
            return (start, String::new());
        }
        let deleted_text = self.get_range(start, del_end);

        let root = self.root.take();
        let (mut left, mid_and_right) = self.split_by_offset(root, start);
        let (_, mut right) = self.split_by_offset(mid_and_right, del_end - start);

        // If deleting the middle brought a trailing `\r` on `left` adjacent to a leading `\n`
        // on `right`, stitch them into a single atomic `\r\n` piece.
        let needs_crlf_stitch = left
            .as_deref()
            .and_then(|n| n.last_byte(&self.original, &self.add_buffer))
            == Some(b'\r')
            && right
                .as_deref()
                .and_then(|n| n.first_byte(&self.original, &self.add_buffer))
                == Some(b'\n');
        if needs_crlf_stitch {
            let (new_left, _) = Node::pop_rightmost_byte(left, &self.original, &self.add_buffer);
            let (new_right, _) = Node::pop_leftmost_byte(right, &self.original, &self.add_buffer);
            left = new_left;
            right = new_right;
            let add_start = self.add_buffer.len();
            self.add_buffer.push_str("\r\n");
            self.add_lf_offsets.push(add_start + 1);
            let mid = Box::new(Node::new(Piece::new(PieceSource::Add, add_start, 2, 1)));
            left = Some(Node::join_avl(left, mid, None));
        }

        self.root = Node::concat_avl(left, right);
        self.revision = next_piece_table_revision();
        (start, deleted_text)
    }

    /// Delete `length` bytes starting from `offset` in O(log n + length) time. Returns the deleted text.
    pub fn delete(&mut self, offset: usize, length: usize) -> String {
        self.delete_aligned(offset, length).1
    }

    /// Visit raw UTF-8 piece slices intersecting `[start, end)` in document order with zero heap allocation.
    /// Callback receives `(doc_offset, slice)` and returns `true` to continue or `false` to stop early.
    pub fn visit_pieces_in_range<F>(&self, start: usize, end: usize, mut f: F)
    where
        F: FnMut(usize, &str) -> bool,
    {
        let total = self.len();
        let start = start.min(total);
        let end = end.min(total);
        if start >= end {
            return;
        }
        let _ = self.visit_pieces_recursive(&self.root, 0, start, end, &mut f);
    }

    /// Visit raw byte slices intersecting `[start, end)` in document order with zero heap allocation.
    /// Safe for arbitrary byte offsets even if `start` or `end` lands inside a multi-byte UTF-8 sequence.
    pub fn visit_piece_bytes_in_range<F>(&self, start: usize, end: usize, mut f: F)
    where
        F: FnMut(usize, &[u8]) -> bool,
    {
        let total = self.len();
        let start = start.min(total);
        let end = end.min(total);
        if start >= end {
            return;
        }
        let _ = self.visit_piece_bytes_recursive(&self.root, 0, start, end, &mut f);
    }

    fn visit_piece_bytes_recursive<F>(
        &self,
        node: &Option<Box<Node>>,
        node_start: usize,
        req_start: usize,
        req_end: usize,
        f: &mut F,
    ) -> bool
    where
        F: FnMut(usize, &[u8]) -> bool,
    {
        let Some(n) = node else {
            return true;
        };
        if node_start >= req_end || node_start + n.subtree_length <= req_start {
            return true;
        }
        let left_len = Node::subtree_length(&n.left);
        let mid_start = node_start + left_len;
        let mid_end = mid_start + n.piece.length;

        if req_start < mid_start
            && !self.visit_piece_bytes_recursive(&n.left, node_start, req_start, req_end, f)
        {
            return false;
        }
        if mid_end > req_start && mid_start < req_end {
            let seg_start = req_start.max(mid_start) - mid_start;
            let seg_end = req_end.min(mid_end) - mid_start;
            let bytes = match n.piece.source {
                PieceSource::Original => {
                    &self.original.as_bytes()[n.piece.start + seg_start..n.piece.start + seg_end]
                }
                PieceSource::Add => {
                    &self.add_buffer.as_bytes()[n.piece.start + seg_start..n.piece.start + seg_end]
                }
            };
            if !f(mid_start + seg_start, bytes) {
                return false;
            }
        }
        !(req_end > mid_end
            && !self.visit_piece_bytes_recursive(&n.right, mid_end, req_start, req_end, f))
    }

    fn visit_pieces_recursive<F>(
        &self,
        node: &Option<Box<Node>>,
        node_start: usize,
        req_start: usize,
        req_end: usize,
        f: &mut F,
    ) -> bool
    where
        F: FnMut(usize, &str) -> bool,
    {
        let Some(n) = node else {
            return true;
        };
        if node_start >= req_end || node_start + n.subtree_length <= req_start {
            return true;
        }
        let left_len = Node::subtree_length(&n.left);
        let mid_start = node_start + left_len;
        let mid_end = mid_start + n.piece.length;

        if req_start < mid_start
            && !self.visit_pieces_recursive(&n.left, node_start, req_start, req_end, f)
        {
            return false;
        }
        if mid_end > req_start && mid_start < req_end {
            let seg_start = req_start.max(mid_start) - mid_start;
            let seg_end = req_end.min(mid_end) - mid_start;
            let buf: &str = match n.piece.source {
                PieceSource::Original => &self.original,
                PieceSource::Add => &self.add_buffer,
            };
            let mut s = (n.piece.start + seg_start).min(buf.len());
            let mut e = (n.piece.start + seg_end).min(buf.len());
            while s > n.piece.start && !buf.is_char_boundary(s) {
                s -= 1;
            }
            while e > s && !buf.is_char_boundary(e) {
                e -= 1;
            }
            if e > s && !f(mid_start + (s - n.piece.start), &buf[s..e]) {
                return false;
            }
        }
        !(req_end > mid_end
            && !self.visit_pieces_recursive(&n.right, mid_end, req_start, req_end, f))
    }

    /// Append text in `[start, end)` into an existing `String` buffer without allocating a new `String`.
    pub fn copy_range_into(&self, start: usize, end: usize, out: &mut String) {
        let total = self.len();
        let start = start.min(total);
        let end = end.min(total);
        if start >= end {
            return;
        }
        out.reserve(end - start);
        self.collect_range_recursive(&self.root, 0, start, end, out);
    }

    /// Find the first document byte offset of `needle` within `[start, end)` without materializing the buffer.
    pub fn find_bytes_in_range(&self, start: usize, end: usize, needle: &[u8]) -> Option<usize> {
        let total = self.len();
        let start = start.min(total);
        let end = end.min(total);
        if needle.is_empty() {
            return Some(start);
        }
        if start >= end || end - start < needle.len() {
            return None;
        }

        let nlen = needle.len();
        let first_byte = needle[0];
        let overlap_cap = nlen - 1;
        let mut tail: Vec<u8> = Vec::with_capacity(overlap_cap);
        let mut bridge: Vec<u8> = Vec::with_capacity(overlap_cap * 2);
        let mut found: Option<usize> = None;

        self.visit_piece_bytes_in_range(start, end, |doc_off, bytes| {
            if bytes.is_empty() {
                return true;
            }

            // 1. Check matches spanning the piece boundary via small `tail + prefix` bridge.
            if !tail.is_empty() && overlap_cap > 0 {
                let take = bytes.len().min(overlap_cap);
                bridge.clear();
                bridge.extend_from_slice(&tail);
                bridge.extend_from_slice(&bytes[..take]);
                if bridge.len() >= nlen {
                    if let Some(rel) = find_subslice(&bridge, needle, first_byte) {
                        if rel < tail.len() {
                            found = Some(doc_off - tail.len() + rel);
                            return false;
                        }
                    }
                }
            }

            // 2. Check matches wholly inside the current piece slice (zero copy).
            if bytes.len() >= nlen {
                if let Some(rel) = find_subslice(bytes, needle, first_byte) {
                    found = Some(doc_off + rel);
                    return false;
                }
            }

            // 3. Update rolling tail of at most `nlen - 1` bytes.
            if overlap_cap > 0 {
                if bytes.len() >= overlap_cap {
                    tail.clear();
                    tail.extend_from_slice(&bytes[bytes.len() - overlap_cap..]);
                } else {
                    let combined = tail.len() + bytes.len();
                    if combined > overlap_cap {
                        let drop_n = combined - overlap_cap;
                        tail.drain(..drop_n);
                    }
                    tail.extend_from_slice(bytes);
                }
            }
            true
        });

        found
    }

    /// Returns `true` if `needle` appears anywhere in the buffer (streaming, zero full-buffer copy).
    pub fn contains_bytes(&self, needle: &[u8]) -> bool {
        self.find_bytes_in_range(0, self.len(), needle).is_some()
    }

    /// Find the first document byte offset of `needle` in `[start, end)` without materializing the buffer.
    pub fn find_in_range(&self, start: usize, end: usize, needle: &str) -> Option<usize> {
        self.find_bytes_in_range(start, end, needle.as_bytes())
    }

    /// Returns the byte length of line `line_index` excluding trailing `\r\n` or `\n`, in O(log n) with zero allocation.
    pub fn line_len_bytes(&self, line_index: usize) -> Option<usize> {
        let (start, mut end) = self.get_line_offsets(line_index)?;
        if end > start && self.get_byte(end - 1) == Some(b'\n') {
            end -= 1;
            if end > start && self.get_byte(end - 1) == Some(b'\r') {
                end -= 1;
            }
        }
        Some(end.saturating_sub(start))
    }

    /// Returns `true` if line `line_index` starts with `prefix` without allocating the full line.
    pub fn line_starts_with(&self, line_index: usize, prefix: &str) -> bool {
        if prefix.is_empty() {
            return line_index < self.line_count();
        }
        let Some((start, end)) = self.get_line_offsets(line_index) else {
            return false;
        };
        let mut content_end = end;
        if content_end > start && self.get_byte(content_end - 1) == Some(b'\n') {
            content_end -= 1;
            if content_end > start && self.get_byte(content_end - 1) == Some(b'\r') {
                content_end -= 1;
            }
        }
        let target = prefix.as_bytes();
        if content_end.saturating_sub(start) < target.len() {
            return false;
        }
        let mut matched = 0usize;
        let mut ok = true;
        self.visit_piece_bytes_in_range(start, start + target.len(), |_off, sb| {
            let take = sb.len().min(target.len() - matched);
            if sb[..take] != target[matched..matched + take] {
                ok = false;
                return false;
            }
            matched += take;
            matched < target.len()
        });
        ok && matched == target.len()
    }

    /// Count `(crlf_count, lf_only_count)` across the entire buffer in a single zero-copy pass.
    pub fn detect_eol_counts(&self) -> (usize, usize) {
        let mut crlf = 0usize;
        let mut lf_only = 0usize;
        let mut prev_cr = false;
        self.visit_piece_bytes_in_range(0, self.len(), |_off, bytes| {
            for &b in bytes {
                if b == b'\n' {
                    if prev_cr {
                        crlf += 1;
                    } else {
                        lf_only += 1;
                    }
                    prev_cr = false;
                } else {
                    prev_cr = b == b'\r';
                }
            }
            true
        });
        (crlf, lf_only)
    }

    /// Convert all line endings in the buffer to CRLF (`to_crlf == true`) or LF (`to_crlf == false`).
    /// Returns `true` if any line ending in the buffer was modified.
    pub fn replace_all_eol(&mut self, to_crlf: bool) -> bool {
        let (crlf_count, lf_only_count) = self.detect_eol_counts();
        if to_crlf {
            if lf_only_count == 0 {
                return false;
            }
        } else if crlf_count == 0 {
            return false;
        }

        let expected_len = if to_crlf {
            self.len() + lf_only_count
        } else {
            self.len().saturating_sub(crlf_count)
        };
        let mut rebuilt = String::with_capacity(expected_len);
        let mut orig_lf_offsets = Vec::with_capacity(crlf_count + lf_only_count);
        let mut pending_cr = false;

        self.visit_pieces_in_range(0, self.len(), |_off, slice| {
            let bytes = slice.as_bytes();
            let mut seg_start = 0usize;
            for (i, &b) in bytes.iter().enumerate() {
                if pending_cr {
                    if b == b'\n' {
                        // We had a pending `\r` right before this `\n` (which was at i == 0).
                        if to_crlf {
                            rebuilt.push('\r');
                        }
                        orig_lf_offsets.push(rebuilt.len());
                        rebuilt.push('\n');
                        seg_start = i + 1;
                        pending_cr = false;
                        continue;
                    } else {
                        rebuilt.push('\r');
                        pending_cr = false;
                    }
                }
                if b == b'\r' {
                    if i > seg_start {
                        rebuilt.push_str(&slice[seg_start..i]);
                    }
                    pending_cr = true;
                    seg_start = i + 1;
                } else if b == b'\n' {
                    if i > seg_start {
                        rebuilt.push_str(&slice[seg_start..i]);
                    }
                    if to_crlf {
                        rebuilt.push('\r');
                    }
                    orig_lf_offsets.push(rebuilt.len());
                    rebuilt.push('\n');
                    seg_start = i + 1;
                }
            }
            if seg_start < slice.len() {
                rebuilt.push_str(&slice[seg_start..]);
            }
            true
        });
        if pending_cr {
            rebuilt.push('\r');
        }

        let len = rebuilt.len();
        let lf = orig_lf_offsets.len();
        self.original = rebuilt;
        self.add_buffer.clear();
        self.orig_lf_offsets = orig_lf_offsets;
        self.add_lf_offsets.clear();
        self.revision = next_piece_table_revision();
        self.root = if len > 0 {
            Some(Box::new(Node::new(Piece::new(
                PieceSource::Original,
                0,
                len,
                lf,
            ))))
        } else {
            None
        };
        true
    }

    /// Extract text in range [start_offset, end_offset) in O(log n + output_len).
    pub fn get_range(&self, start: usize, end: usize) -> String {
        let total = self.len();
        let start = std::cmp::min(start, total);
        let end = std::cmp::min(end, total);
        if start >= end {
            return String::new();
        }

        let mut result = String::with_capacity(end - start);
        self.collect_range_recursive(&self.root, 0, start, end, &mut result);
        result
    }

    fn collect_range_recursive(
        &self,
        node: &Option<Box<Node>>,
        node_start: usize,
        req_start: usize,
        req_end: usize,
        out: &mut String,
    ) {
        let Some(n) = node else {
            return;
        };
        if node_start >= req_end || node_start + n.subtree_length <= req_start {
            return;
        }
        let left_len = Node::subtree_length(&n.left);
        let mid_start = node_start + left_len;
        let mid_end = mid_start + n.piece.length;

        if req_start < mid_start {
            self.collect_range_recursive(&n.left, node_start, req_start, req_end, out);
        }
        if mid_end > req_start && mid_start < req_end {
            let seg_start = req_start.max(mid_start) - mid_start;
            let seg_end = req_end.min(mid_end) - mid_start;
            let slice = match n.piece.source {
                PieceSource::Original => {
                    &self.original[n.piece.start + seg_start..n.piece.start + seg_end]
                }
                PieceSource::Add => {
                    &self.add_buffer[n.piece.start + seg_start..n.piece.start + seg_end]
                }
            };
            out.push_str(slice);
        }
        if req_end > mid_end {
            self.collect_range_recursive(&n.right, mid_end, req_start, req_end, out);
        }
    }

    /// Extract entire content as a String.
    #[allow(clippy::inherent_to_string_shadow_display)]
    pub fn to_string(&self) -> String {
        self.get_range(0, self.len())
    }

    /// Get content of a line (0-indexed). Returns line content without trailing newline in O(log n + line_len).
    pub fn get_line_content(&self, line_index: usize) -> Option<String> {
        let mut line_str = String::new();
        self.copy_line_content_into(line_index, &mut line_str)
            .then_some(line_str)
    }

    /// Copy the content of 0-indexed `line_index` (without trailing `\r\n` or `\n`) into `out`,
    /// clearing `out` first so callers can reuse its heap allocation across lines.
    pub fn copy_line_content_into(&self, line_index: usize, out: &mut String) -> bool {
        let Some((start_offset, end_offset)) = self.get_line_offsets(line_index) else {
            return false;
        };
        out.clear();
        self.copy_range_into(start_offset, end_offset, out);
        if out.ends_with("\r\n") {
            out.truncate(out.len() - 2);
        } else if out.ends_with('\n') {
            out.truncate(out.len() - 1);
        }
        true
    }

    fn visit_piece_strs_in_order<'a>(
        &'a self,
        node: &'a Option<Box<Node>>,
        visitor: &mut impl FnMut(&'a str),
    ) {
        let Some(n) = node else {
            return;
        };
        self.visit_piece_strs_in_order(&n.left, visitor);
        if n.piece.length > 0 {
            let slice = match n.piece.source {
                PieceSource::Original => {
                    &self.original[n.piece.start..n.piece.start + n.piece.length]
                }
                PieceSource::Add => {
                    &self.add_buffer[n.piece.start..n.piece.start + n.piece.length]
                }
            };
            visitor(slice);
        }
        self.visit_piece_strs_in_order(&n.right, visitor);
    }

    /// Visit every 0-indexed logical line (`0..self.line_count()`) in document order with
    /// trailing `\r\n` or `\n` stripped, borrowing directly from piece buffers when a line
    /// does not cross a piece boundary.
    pub fn for_each_line(&self, mut visitor: impl FnMut(usize, &str)) {
        let mut line_idx = 0usize;
        let mut carry = String::new();
        self.visit_piece_strs_in_order(&self.root, &mut |slice| {
            let mut rest = slice;
            while let Some(nl) = rest.find('\n') {
                let head = &rest[..nl];
                if carry.is_empty() {
                    let line = head.strip_suffix('\r').unwrap_or(head);
                    visitor(line_idx, line);
                } else {
                    carry.push_str(head);
                    if carry.ends_with('\r') {
                        carry.pop();
                    }
                    visitor(line_idx, &carry);
                    carry.clear();
                }
                line_idx += 1;
                rest = &rest[nl + 1..];
            }
            if !rest.is_empty() {
                carry.push_str(rest);
            }
        });
        visitor(line_idx, &carry);
    }

    /// Document byte offset of the 0-indexed `lf_idx`-th `\n` character in O(log n + log L).
    fn nth_lf_doc_offset(&self, mut lf_idx: usize) -> Option<usize> {
        let mut cur = &self.root;
        let mut acc_bytes = 0usize;
        while let Some(n) = cur {
            let left_lfs = Node::subtree_line_feeds(&n.left);
            let left_bytes = Node::subtree_length(&n.left);
            if lf_idx < left_lfs {
                cur = &n.left;
            } else if lf_idx < left_lfs + n.piece.line_feeds {
                let rel = self.nth_lf_in_slice(n.piece.source, n.piece.start, lf_idx - left_lfs)?;
                return Some(acc_bytes + left_bytes + rel);
            } else {
                lf_idx -= left_lfs + n.piece.line_feeds;
                acc_bytes += left_bytes + n.piece.length;
                cur = &n.right;
            }
        }
        None
    }

    /// Get `(start_offset, end_offset)` for line `line_index` (0-indexed) in O(log n + log L).
    pub fn get_line_offsets(&self, line_index: usize) -> Option<(usize, usize)> {
        let total_lines = self.line_count();
        if line_index >= total_lines {
            return None;
        }
        let line_start = if line_index == 0 {
            0
        } else {
            self.nth_lf_doc_offset(line_index - 1)? + 1
        };
        let line_end = if line_index + 1 < total_lines {
            self.nth_lf_doc_offset(line_index)? + 1
        } else {
            self.len()
        };
        Some((line_start, line_end))
    }

    /// Returns the raw byte at the given 0-indexed byte offset in O(log n).
    pub fn get_byte(&self, mut offset: usize) -> Option<u8> {
        if offset >= self.len() {
            return None;
        }
        let mut cur = &self.root;
        while let Some(n) = cur {
            let left_len = Node::subtree_length(&n.left);
            if offset < left_len {
                cur = &n.left;
            } else if offset < left_len + n.piece.length {
                let rel = offset - left_len;
                let b = match n.piece.source {
                    PieceSource::Original => self.original.as_bytes()[n.piece.start + rel],
                    PieceSource::Add => self.add_buffer.as_bytes()[n.piece.start + rel],
                };
                return Some(b);
            } else {
                offset -= left_len + n.piece.length;
                cur = &n.right;
            }
        }
        None
    }

    /// Count line feeds strictly before document byte `offset` in O(log n + log L).
    fn count_lfs_before_offset(&self, mut offset: usize) -> usize {
        let mut cur = &self.root;
        let mut lfs = 0usize;
        while let Some(n) = cur {
            if offset == 0 {
                break;
            }
            let left_len = Node::subtree_length(&n.left);
            if offset <= left_len {
                cur = &n.left;
            } else {
                lfs += Node::subtree_line_feeds(&n.left);
                let into_piece = offset - left_len;
                if into_piece <= n.piece.length {
                    lfs += self.count_lf_in_slice(n.piece.source, n.piece.start, into_piece);
                    if into_piece < n.piece.length {
                        break;
                    }
                    offset = 0;
                    cur = &n.right;
                } else {
                    lfs += n.piece.line_feeds;
                    offset = into_piece - n.piece.length;
                    cur = &n.right;
                }
            }
        }
        lfs
    }

    /// Convert a 0-indexed byte offset to (line, column) Position in O(log n + line_len).
    /// The returned column is in UTF-16 code units (per LSP protocol specification).
    pub fn offset_to_position(&self, offset: usize) -> (usize, usize) {
        let offset = std::cmp::min(offset, self.len());
        let offset = self.floor_char_boundary(offset);
        if offset == 0 {
            return (0, 0);
        }
        let cur_line = self.count_lfs_before_offset(offset);
        let line_start = if cur_line == 0 {
            0
        } else {
            self.nth_lf_doc_offset(cur_line - 1).map_or(0, |lf| lf + 1)
        };
        // Count in place: copying a megabyte-long line for every cursor move is what made
        // moving in very long lines slow.
        let mut col = 0usize;
        let mut last = 0u8;
        self.visit_piece_bytes_in_range(line_start, offset, |_, bytes| {
            col += utf16_len_of_utf8(bytes);
            if let Some(&b) = bytes.last() {
                last = b;
            }
            true
        });
        if last == b'\r' {
            col -= 1;
        }
        (cur_line, col)
    }

    /// Convert (line, column) Position to 0-indexed byte offset in O(log n + line_len).
    /// `col` represents character offset in UTF-16 code units (per LSP protocol specification).
    pub fn position_to_offset(&self, line: usize, col: usize) -> usize {
        match self.get_line_offsets(line) {
            Some((start, end)) => {
                if start >= end {
                    return start;
                }
                let mut content_end = end;
                if self.get_byte(end - 1) == Some(b'\n') {
                    content_end -= 1;
                    if content_end > start && self.get_byte(content_end - 1) == Some(b'\r') {
                        content_end -= 1;
                    }
                }
                // Walk the bytes in place (see `offset_to_position`).
                let mut utf16 = 0usize;
                let mut found = None;
                self.visit_piece_bytes_in_range(start, content_end, |doc_off, bytes| {
                    for (i, &b) in bytes.iter().enumerate() {
                        if b & 0xC0 != 0x80 {
                            let units = if b >= 0xF0 { 2 } else { 1 };
                            if utf16 + units > col {
                                found = Some(doc_off + i);
                                return false;
                            }
                            utf16 += units;
                        }
                    }
                    true
                });
                found.unwrap_or(content_end)
            }
            None => self.len(),
        }
    }
}

/// UTF-16 length of UTF-8 `bytes`: one unit per character, two for characters outside the
/// Basic Multilingual Plane (4-byte sequences). Counts lead bytes, so it vectorizes well.
pub fn utf16_len_of_utf8(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .map(|&b| usize::from(b & 0xC0 != 0x80) + usize::from(b >= 0xF0))
        .sum()
}

fn find_subslice(haystack: &[u8], needle: &[u8], first: u8) -> Option<usize> {
    let nlen = needle.len();
    if nlen == 0 {
        return Some(0);
    }
    if haystack.len() < nlen {
        return None;
    }
    let last_start = haystack.len() - nlen;
    let mut i = 0;
    while i <= last_start {
        if haystack[i] == first && haystack[i..i + nlen] == *needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

impl fmt::Display for PieceTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_string())
    }
}

/// Translate a 0-indexed column in UTF-16 code units to a 0-indexed byte offset within a string slice.
/// If `col` exceeds the UTF-16 length of `s`, `s.len()` is returned.
pub fn utf16_col_to_byte_offset(s: &str, col: usize) -> usize {
    // ASCII prefix: one byte per UTF-16 unit.
    let bytes = s.as_bytes();
    let head = col.min(bytes.len());
    let ascii = bytes[..head].iter().position(|&b| b >= 0x80).unwrap_or(head);
    if ascii == head {
        return head;
    }
    let mut utf16_count = ascii;
    let mut byte_offset = ascii;

    for ch in s[ascii..].chars() {
        let ch_utf16_len = ch.len_utf16();
        if utf16_count + ch_utf16_len > col {
            break;
        }
        utf16_count += ch_utf16_len;
        byte_offset += ch.len_utf8();
    }

    byte_offset
}

/// Translate a 0-indexed byte offset to a 0-indexed column in UTF-16 code units within a string slice.
/// If `byte_offset` exceeds `s.len()`, it is clamped to `s.len()`.
/// If `byte_offset` falls within a multi-byte character, it is floored to that character's start.
pub fn byte_offset_to_utf16_col(s: &str, byte_offset: usize) -> usize {
    let byte_offset = std::cmp::min(byte_offset, s.len());
    let mut aligned = byte_offset;
    while aligned > 0 && !s.is_char_boundary(aligned) {
        aligned -= 1;
    }
    utf16_len_of_utf8(&s.as_bytes()[..aligned])
}

/// Visual monospace cell width of a single extended grapheme cluster.
#[inline]
pub fn grapheme_display_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        1
    } else {
        UnicodeWidthStr::width(grapheme)
    }
}

/// Visual monospace cell width of a string slice using `unicode-width`.
pub fn str_display_width(s: &str) -> usize {
    s.graphemes(true).map(grapheme_display_width).sum()
}

/// Number of leading bytes of `bytes` (at most `limit`) that are printable ASCII and each a
/// grapheme cluster of display width 1 on its own. A printable ASCII byte followed by a
/// non-ASCII character is left out, as that character may be a combining mark that joins it.
/// Lets the column conversions below skip grapheme segmentation for the ASCII stretches that
/// make up most code, so a cursor move in a megabyte-long line stays cheap (hand-test note C3).
fn simple_ascii_prefix(bytes: &[u8], limit: usize) -> usize {
    let bytes = &bytes[..bytes.len().min(limit.saturating_add(1))];
    let n = bytes
        .iter()
        .position(|b| !(0x20..0x7f).contains(b))
        .unwrap_or(bytes.len());
    let n = if n < bytes.len() && bytes[n] >= 0x80 {
        n.saturating_sub(1)
    } else {
        n
    };
    n.min(limit)
}

/// Convert a UTF-16 column within a line slice to its visual monospace display column.
pub fn utf16_col_to_display_col(s: &str, utf16_col: usize) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut utf16_acc = 0usize;
    let mut disp_acc = 0usize;
    while i < bytes.len() && utf16_acc < utf16_col {
        let run = simple_ascii_prefix(&bytes[i..], utf16_col - utf16_acc);
        if run > 0 {
            i += run;
            utf16_acc += run;
            disp_acc += run;
            continue;
        }
        let Some(g) = s[i..].graphemes(true).next() else {
            break;
        };
        let g_u16: usize = g.chars().map(|c| c.len_utf16()).sum();
        if utf16_acc + g_u16 > utf16_col {
            break;
        }
        utf16_acc += g_u16;
        disp_acc += grapheme_display_width(g);
        i += g.len();
    }
    disp_acc
}

/// Convert a visual monospace display column within a line slice to the nearest
/// non-exceeding UTF-16 column snapped to a grapheme cluster boundary.
pub fn display_col_to_utf16_col(s: &str, target_display_col: usize) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut disp_acc = 0usize;
    let mut utf16_acc = 0usize;
    while i < bytes.len() {
        let run = simple_ascii_prefix(&bytes[i..], target_display_col.saturating_sub(disp_acc));
        if run > 0 {
            i += run;
            utf16_acc += run;
            disp_acc += run;
            continue;
        }
        let Some(g) = s[i..].graphemes(true).next() else {
            break;
        };
        let gw = grapheme_display_width(g);
        if disp_acc + gw > target_display_col {
            break;
        }
        disp_acc += gw;
        utf16_acc += g.chars().map(|c| c.len_utf16()).sum::<usize>();
        i += g.len();
    }
    utf16_acc
}

/// Convert a fractional visual display column (e.g. from mouse X coordinate) to the
/// closest grapheme-aligned UTF-16 column.
pub fn display_x_col_to_utf16_col(s: &str, target_display_x: f32) -> usize {
    if !target_display_x.is_finite() || target_display_x <= 0.0 {
        return 0;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut disp_acc = 0usize;
    let mut utf16_acc = 0usize;
    while i < bytes.len() {
        // A width-1 cluster is taken while the target lies at or past its midpoint.
        let past_mid = target_display_x - disp_acc as f32 - 0.5;
        let limit = if past_mid >= 0.0 {
            (past_mid.floor() as usize).saturating_add(1)
        } else {
            0
        };
        let run = simple_ascii_prefix(&bytes[i..], limit);
        if run > 0 {
            i += run;
            utf16_acc += run;
            disp_acc += run;
            continue;
        }
        let Some(g) = s[i..].graphemes(true).next() else {
            break;
        };
        let gw = grapheme_display_width(g);
        let midpoint = disp_acc as f32 + (gw as f32) * 0.5;
        if target_display_x < midpoint {
            break;
        }
        disp_acc += gw;
        utf16_acc += g.chars().map(|c| c.len_utf16()).sum::<usize>();
        i += g.len();
    }
    utf16_acc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_piece_table_basic_editing() {
        let mut table = PieceTable::from_str("Hello World");
        assert_eq!(table.to_string(), "Hello World");
        assert_eq!(table.len(), 11);
        assert_eq!(table.line_count(), 1);

        // Insert in middle
        table.insert(6, "Brave ");
        assert_eq!(table.to_string(), "Hello Brave World");

        // Insert at end
        table.insert(table.len(), "!");
        assert_eq!(table.to_string(), "Hello Brave World!");

        // Insert at beginning
        table.insert(0, "> ");
        assert_eq!(table.to_string(), "> Hello Brave World!");

        // Delete "Brave "
        let deleted = table.delete(8, 6);
        assert_eq!(deleted, "Brave ");
        assert_eq!(table.to_string(), "> Hello World!");
    }

    #[test]
    fn test_piece_table_multiline_and_positions() {
        let content = "line 1\nline 2\nline 3";
        let mut table = PieceTable::from_str(content);
        assert_eq!(table.line_count(), 3);
        assert_eq!(table.get_line_content(0), Some("line 1".to_string()));
        assert_eq!(table.get_line_content(1), Some("line 2".to_string()));
        assert_eq!(table.get_line_content(2), Some("line 3".to_string()));

        // Position to offset
        let off_l1_c0 = table.position_to_offset(1, 0);
        assert_eq!(off_l1_c0, 7); // "line 1\n" is 7 bytes

        let (line, col) = table.offset_to_position(7);
        assert_eq!(line, 1);
        assert_eq!(col, 0);

        // Insert a new line
        table.insert(7, "inserted line\n");
        assert_eq!(table.line_count(), 4);
        assert_eq!(table.get_line_content(1), Some("inserted line".to_string()));
        assert_eq!(table.get_line_content(2), Some("line 2".to_string()));
    }

    #[test]
    fn test_piece_table_stress_fuzz() {
        let mut table = PieceTable::from_str("fn main() {\n    println!(\"RustCode\");\n}\n");
        let mut reference = "fn main() {\n    println!(\"RustCode\");\n}\n".to_string();

        let edits = vec![
            (12, "let x = 42;\n    "),
            (0, "// Header comment\n"),
            (30, "/* inline */"),
        ];

        for (offset, text) in edits {
            table.insert(offset, text);
            reference.insert_str(offset, text);
            assert_eq!(table.to_string(), reference);
        }

        // Delete test
        let del_text = table.delete(5, 10);
        let ref_del: String = reference.drain(5..15).collect();
        assert_eq!(del_text, ref_del);
        assert_eq!(table.to_string(), reference);
    }

    #[test]
    fn test_piece_table_trailing_newlines_and_utf8() {
        // Test trailing newline handling
        let table = PieceTable::from_str("line 1\nline 2\n");
        assert_eq!(table.line_count(), 3);
        assert_eq!(table.get_line_content(0), Some("line 1".to_string()));
        assert_eq!(table.get_line_content(1), Some("line 2".to_string()));
        assert_eq!(table.get_line_content(2), Some("".to_string()));
        assert_eq!(table.get_line_content(3), None);

        // Empty file
        let empty = PieceTable::new();
        assert_eq!(empty.line_count(), 1);
        assert_eq!(empty.get_line_content(0), Some("".to_string()));

        // Multibyte UTF-8 characters (emoji, CJK) across piece edits
        let mut utf8_table = PieceTable::from_str("Hello 🚀 世界!\n");
        assert_eq!(utf8_table.line_count(), 2);
        assert_eq!(utf8_table.get_line_content(0), Some("Hello 🚀 世界!".to_string()));

        // Insert within multibyte text
        utf8_table.insert(utf8_table.len() - 1, " 🦀");
        assert_eq!(utf8_table.get_line_content(0), Some("Hello 🚀 世界! 🦀".to_string()));

        // Delete without panic even on unaligned boundary
        let _ = utf8_table.delete(6, 3);
        assert!(!utf8_table.is_empty());
    }

    #[test]
    fn test_piece_table_prev_next_char_boundaries() {
        let table = PieceTable::from_str("a🦀b");
        assert_eq!(table.len(), 6);
        assert_eq!(table.prev_char_boundary(0), 0);
        assert_eq!(table.prev_char_boundary(1), 0);
        assert_eq!(table.prev_char_boundary(5), 1);
        assert_eq!(table.prev_char_boundary(6), 5);

        assert_eq!(table.next_char_boundary(0), 1);
        assert_eq!(table.next_char_boundary(1), 5);
        assert_eq!(table.next_char_boundary(5), 6);
        assert_eq!(table.next_char_boundary(6), 6);
    }

    #[test]
    fn test_piece_table_multibyte_no_trailing_newline_no_panic() {
        let table = PieceTable::from_str("Hello 🦀");
        assert_eq!(table.len(), 10);
        assert_eq!(table.line_count(), 1);

        // Verify position_to_offset never panics on multi-byte characters at EOF without newline
        assert_eq!(table.position_to_offset(0, 0), 0);
        assert_eq!(table.position_to_offset(0, 5), 5); // after 'Hello'
        assert_eq!(table.position_to_offset(0, 6), 6); // before '🦀'
        assert_eq!(table.position_to_offset(0, 7), 6); // inside '🦀' (floored to char start)
        assert_eq!(table.position_to_offset(0, 8), 10); // after '🦀'
        assert_eq!(table.position_to_offset(0, 100), 10); // clamped at content end

        // Verify offset_to_position translates UTF-8 bytes to UTF-16 columns
        assert_eq!(table.offset_to_position(0), (0, 0));
        assert_eq!(table.offset_to_position(6), (0, 6));
        assert_eq!(table.offset_to_position(10), (0, 8));

        // Test with accented character at EOF
        let table_accent = PieceTable::from_str("abc é");
        assert_eq!(table_accent.len(), 6);
        assert_eq!(table_accent.position_to_offset(0, 0), 0);
        assert_eq!(table_accent.position_to_offset(0, 4), 4);
        assert_eq!(table_accent.position_to_offset(0, 5), 6);
        assert_eq!(table_accent.offset_to_position(6), (0, 5));
    }

    #[test]
    fn test_piece_table_multibyte_with_trailing_newline_no_panic() {
        let table = PieceTable::from_str("Hello 🦀\n");
        assert_eq!(table.len(), 11);
        assert_eq!(table.line_count(), 2);

        // Verify position_to_offset never panics on multi-byte char preceded by newline
        assert_eq!(table.position_to_offset(0, 0), 0);
        assert_eq!(table.position_to_offset(0, 6), 6); // before '🦀'
        assert_eq!(table.position_to_offset(0, 7), 6); // inside '🦀'
        assert_eq!(table.position_to_offset(0, 8), 10); // after '🦀' (before '\n')
        assert_eq!(table.position_to_offset(0, 100), 10); // clamped before '\n'

        // Line 1 is empty line after '\n'
        assert_eq!(table.position_to_offset(1, 0), 11);
        assert_eq!(table.position_to_offset(1, 5), 11);

        assert_eq!(table.offset_to_position(10), (0, 8));
        assert_eq!(table.offset_to_position(11), (1, 0));

        // Test with CRLF
        let table_crlf = PieceTable::from_str("Hello 🦀\r\nworld");
        assert_eq!(table_crlf.position_to_offset(0, 8), 10); // before \r\n
        assert_eq!(table_crlf.position_to_offset(1, 0), 12);
        assert_eq!(table_crlf.offset_to_position(10), (0, 8));
        assert_eq!(table_crlf.offset_to_position(12), (1, 0));
    }

    #[test]
    fn test_piece_table_cjk_and_surrogate_utf16_mapping() {
        // Line containing emoji and ASCII
        let table = PieceTable::from_str("let s = \"🦀abc\";\n");
        assert_eq!(table.position_to_offset(0, 9), 9);   // before '🦀'
        assert_eq!(table.position_to_offset(0, 11), 13); // after '🦀' = start of "abc"
        assert_eq!(table.position_to_offset(0, 14), 16); // after "abc" = start of '";'

        assert_eq!(table.offset_to_position(9), (0, 9));
        assert_eq!(table.offset_to_position(13), (0, 11));
        assert_eq!(table.offset_to_position(16), (0, 14));

        // Line containing CJK characters: 3 bytes each in UTF-8, 1 UTF-16 code unit
        let cjk_table = PieceTable::from_str("let msg = \"你好世界!\";\n");
        // "let msg = \"" is 11 ASCII chars
        assert_eq!(cjk_table.position_to_offset(0, 11), 11);
        // "你好世界" is 4 characters (4 UTF-16 code units, 12 UTF-8 bytes)
        assert_eq!(cjk_table.position_to_offset(0, 15), 11 + 12); // = 23 (before '!')
        assert_eq!(cjk_table.offset_to_position(23), (0, 15));
    }

    #[test]
    fn test_piece_table_grapheme_boundaries_m3_09() {
        // e + combining acute accent (3 bytes, 2 code points, 1 grapheme),
        // ZWJ family emoji (25 bytes, 7 code points, 1 grapheme),
        // Regional indicator flag (8 bytes, 2 code points, 1 grapheme)
        let sample = "e\u{0301}👨‍👩‍👧‍👦🇺🇸z";
        let table = PieceTable::from_str(sample);
        let b_e_end = "e\u{0301}".len();
        let b_fam_end = b_e_end + "👨‍👩‍👧‍👦".len();
        let b_flag_end = b_fam_end + "🇺🇸".len();

        // Forward grapheme traversal jumps whole clusters
        assert_eq!(table.next_grapheme_boundary(0), b_e_end);
        assert_eq!(table.next_grapheme_boundary(b_e_end), b_fam_end);
        assert_eq!(table.next_grapheme_boundary(b_fam_end), b_flag_end);
        assert_eq!(table.next_grapheme_boundary(b_flag_end), sample.len());

        // Backward grapheme traversal jumps whole clusters
        assert_eq!(table.prev_grapheme_boundary(sample.len()), b_flag_end);
        assert_eq!(table.prev_grapheme_boundary(b_flag_end), b_fam_end);
        assert_eq!(table.prev_grapheme_boundary(b_fam_end), b_e_end);
        assert_eq!(table.prev_grapheme_boundary(b_e_end), 0);

        // Unaligned offsets inside combining / ZWJ clusters snap cleanly without panic
        assert_eq!(table.align_to_grapheme_boundary(1), 0);
        assert_eq!(table.align_to_grapheme_boundary(b_e_end + 4), b_e_end);
        assert_eq!(table.prev_grapheme_boundary(b_e_end + 4), b_e_end);
        assert_eq!(table.next_grapheme_boundary(b_e_end + 4), b_fam_end);
    }

    #[test]
    fn test_piece_table_unicode_display_width_helpers_m3_10() {
        let line = "ab中文🦀c";
        // UTF-16 cols: 'a'=0, 'b'=1, '中'=2, '文'=3, '🦀'=4..6, 'c'=6..7
        // Display cols: 'a'=0, 'b'=1, '中'=2..4, '文'=4..6, '🦀'=6..8, 'c'=8..9
        assert_eq!(str_display_width(line), 9);
        assert_eq!(utf16_col_to_display_col(line, 0), 0);
        assert_eq!(utf16_col_to_display_col(line, 2), 2);
        assert_eq!(utf16_col_to_display_col(line, 3), 4);
        assert_eq!(utf16_col_to_display_col(line, 4), 6);
        assert_eq!(utf16_col_to_display_col(line, 6), 8);
        assert_eq!(utf16_col_to_display_col(line, 7), 9);

        assert_eq!(display_col_to_utf16_col(line, 2), 2);
        assert_eq!(display_col_to_utf16_col(line, 3), 2); // inside '中' clamps to start
        assert_eq!(display_col_to_utf16_col(line, 4), 3);
        assert_eq!(display_col_to_utf16_col(line, 6), 4);
        assert_eq!(display_col_to_utf16_col(line, 8), 6);

        // Rounding click coordinate at right half of '中' ([2, 4)) rounds to after '中'
        assert_eq!(display_x_col_to_utf16_col(line, 2.3), 2);
        assert_eq!(display_x_col_to_utf16_col(line, 3.6), 3);
    }

    #[test]
    fn test_avl_piece_table_height_invariant_and_random_fuzz() {
        let mut table = PieceTable::from_str("initial seed content\nsecond line\n");
        let mut reference = "initial seed content\nsecond line\n".to_string();

        // Deterministic PRNG (SplitMix64) driving 2,500 scattered inserts & deletes
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let next_rand = |s: &mut u64| -> u64 {
            *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = *s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        for step in 0..2_500 {
            let cur_len = table.len();
            if cur_len > 20 && (next_rand(&mut state) % 3 == 0) {
                let off = (next_rand(&mut state) as usize) % cur_len;
                let max_del = (cur_len - off).clamp(1, 12);
                let del_len = ((next_rand(&mut state) as usize) % max_del).max(1);
                let got = table.delete(off, del_len);
                let expected: String = reference.drain(off..off + del_len).collect();
                assert_eq!(got, expected, "delete mismatch at step {}", step);
            } else {
                let off = if cur_len == 0 {
                    0
                } else {
                    (next_rand(&mut state) as usize) % (cur_len + 1)
                };
                let ins = if step % 7 == 0 {
                    "\nln\n"
                } else {
                    "abc_"
                };
                table.insert(off, ins);
                reference.insert_str(off, ins);
            }

            if step % 250 == 0 {
                assert_eq!(table.len(), reference.len());
                assert_eq!(table.to_string(), reference);
                let pcs = table.piece_count().max(1);
                let max_avl_h = (1.45 * ((pcs as f64) + 2.0).log2()).ceil() as usize + 1;
                assert!(
                    table.tree_height() <= max_avl_h,
                    "AVL height {} exceeded bound {} for {} pieces",
                    table.tree_height(),
                    max_avl_h,
                    pcs
                );
            }
        }
        assert_eq!(table.to_string(), reference);
        let sample_line = table.line_count() / 2;
        let expected_line = reference.split('\n').nth(sample_line).unwrap_or("");
        assert_eq!(table.get_line_content(sample_line).as_deref(), Some(expected_line));
    }

    #[test]
    fn test_avl_piece_table_large_buffer_ologn_latency() {
        // ~6 MB synthetic source buffer (100,000 lines)
        let line = "pub fn compute_metric(alpha: usize, beta: usize) -> usize { alpha + beta }\n";
        let big = line.repeat(85_000);
        let mut table = PieceTable::from_str(&big);
        assert_eq!(table.line_count(), 85_001);

        let mid_off = table.position_to_offset(42_500, 10);
        let t0 = std::time::Instant::now();
        table.insert(mid_off, "/* mid-edit */");
        let got_line = table.get_line_content(42_500).unwrap();
        let elapsed = t0.elapsed();

        assert!(got_line.contains("/* mid-edit */"));
        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "O(log n) edit + line lookup took {:?} (expected < 50ms)",
            elapsed
        );
    }

    #[test]
    fn test_piece_table_crlf_split_protection_and_stitching() {
        let mut table = PieceTable::from_str("hello\r\nworld\r\n");
        assert!(!table.has_split_crlf());
        assert_eq!(table.detect_eol_counts(), (2, 0));

        // 1. Inserting right between '\r' (index 5) and '\n' (index 6) aligns outside CRLF
        let aligned = table.insert_aligned(6, "!");
        assert_eq!(aligned, 5);
        assert_eq!(table.to_string(), "hello!\r\nworld\r\n");
        assert!(!table.has_split_crlf());
        assert_eq!(table.line_count(), 3);
        assert_eq!(table.get_line_content(0).as_deref(), Some("hello!"));

        // 2. Deleting only '\r' or only '\n' of a CRLF deletes the entire CRLF pair
        let (del_off, deleted) = table.delete_aligned(6, 1); // '\r'
        assert_eq!(del_off, 6);
        assert_eq!(deleted, "\r\n");
        assert_eq!(table.to_string(), "hello!world\r\n");
        assert!(!table.has_split_crlf());

        let (del_off2, deleted2) = table.delete_aligned(12, 1); // '\n' of final "\r\n"
        assert_eq!(del_off2, 11);
        assert_eq!(deleted2, "\r\n");
        assert_eq!(table.to_string(), "hello!world");
        assert!(!table.has_split_crlf());

        // 3. Cross-piece CRLF stitching: insert '\r' then '\n' separately
        let mut stitched = PieceTable::from_str("ab");
        stitched.insert(1, "\r");
        stitched.insert(2, "\n");
        assert_eq!(stitched.to_string(), "a\r\nb");
        assert!(!stitched.has_split_crlf());
        assert_eq!(stitched.detect_eol_counts(), (1, 0));
        assert_eq!(stitched.line_count(), 2);
        assert_eq!(stitched.get_line_content(0).as_deref(), Some("a"));
        assert_eq!(stitched.get_line_content(1).as_deref(), Some("b"));

        // 4. Deleting text between '\r' and '\n' stitches the adjacent pieces
        let mut mid_del = PieceTable::from_str("x\rMIDDLE\ny");
        mid_del.delete(2, 6);
        assert_eq!(mid_del.to_string(), "x\r\ny");
        assert!(!mid_del.has_split_crlf());
        assert_eq!(mid_del.detect_eol_counts(), (1, 0));
        assert_eq!(mid_del.get_line_content(0).as_deref(), Some("x"));
        assert_eq!(mid_del.get_line_content(1).as_deref(), Some("y"));
    }

    #[test]
    fn test_piece_table_zero_copy_scanners_and_eol_conversion() {
        let mut table = PieceTable::from_str("alpha 🦀\n<<<");
        table.insert(table.len(), "<<<< HEAD\nbeta\r\ngamma\n");
        assert_eq!(table.line_count(), 5);
        assert_eq!(table.detect_eol_counts(), (1, 3));

        // line_starts_with on multi-byte emoji line where start + prefix.len() splits '🦀' must not panic
        assert!(!table.line_starts_with(0, "<<<<<<<"));
        assert!(table.line_starts_with(0, "alpha 🦀"));
        // Spans Original ("<<<") and Add ("<<<< HEAD") pieces
        assert!(table.line_starts_with(1, "<<<<<<<"));
        assert_eq!(table.line_len_bytes(0), Some("alpha 🦀".len()));
        assert_eq!(table.line_len_bytes(2), Some(4));

        // find_bytes_in_range / find_in_range across piece boundary
        let hit = table.find_in_range(0, table.len(), "<<<<<<< HEAD");
        assert_eq!(hit, Some("alpha 🦀\n".len()));
        assert!(table.contains_bytes(b"<<<<<<<"));
        assert!(!table.contains_bytes(b">>>>>>>"));

        // copy_range_into
        let mut scratch = String::new();
        table.copy_range_into(0, "alpha 🦀".len(), &mut scratch);
        assert_eq!(scratch, "alpha 🦀");

        // replace_all_eol LF <-> CRLF
        assert!(table.replace_all_eol(true));
        assert!(!table.has_split_crlf());
        assert_eq!(table.detect_eol_counts(), (4, 0));
        assert!(!table.replace_all_eol(true));
        assert!(table.replace_all_eol(false));
        assert_eq!(table.detect_eol_counts(), (0, 4));
        assert_eq!(table.get_line_content(0).as_deref(), Some("alpha 🦀"));
        assert_eq!(table.get_line_content(1).as_deref(), Some("<<<<<<< HEAD"));
    }

    #[test]
    fn test_for_each_line_and_copy_line_content_into_across_split_crlf() {
        let mut empty_lines = Vec::new();
        PieceTable::from_str("").for_each_line(|idx, line| empty_lines.push((idx, line.to_string())));
        assert_eq!(empty_lines, vec![(0, String::new())]);

        let mut split = PieceTable::from_str("first\r");
        split.insert(split.len(), "\nsecond\nthird\n");
        let mut visited = Vec::new();
        split.for_each_line(|idx, line| visited.push((idx, line.to_string())));
        assert_eq!(
            visited,
            vec![
                (0, "first".to_string()),
                (1, "second".to_string()),
                (2, "third".to_string()),
                (3, String::new()),
            ]
        );
        let mut buf = String::new();
        for (idx, expected) in visited {
            assert!(split.copy_line_content_into(idx, &mut buf));
            assert_eq!(buf, expected);
        }
        assert!(!split.copy_line_content_into(99, &mut buf));
    }

    /// Grapheme moves read only the text near the cursor (hand-test note C3) but must find
    /// the same boundaries as segmenting the whole line.
    #[test]
    fn grapheme_boundaries_match_whole_line_segmentation() {
        let long_prefix = "x".repeat(3000);
        let flags = "\u{1F1EF}\u{1F1F5}".repeat(700); // regional indicator pairs, > 4 KB
        let samples = [
            format!("{long_prefix}e\u{301}a\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}b\r\nnext"),
            format!("a{flags}z\nend"),
            format!("{}\u{0915}\u{094D}\u{0937}q\n\n\r\nlast", "y".repeat(1500)),
            "\u{1F44D}\u{1F3FD}\u{0301}\u{0301}\u{0301}k".to_string(),
        ];
        for text in &samples {
            let mut pt = PieceTable::from_str(text);
            // Split pieces so windows cross piece boundaries too.
            pt.insert(1, "");
            pt.insert(text.len() / 2 - text.len() / 2 % 4, "");
            let mut boundaries: Vec<usize> = Vec::new();
            let mut line_start = 0;
            for line in text.split_inclusive('\n') {
                boundaries.extend(line.grapheme_indices(true).map(|(i, _)| line_start + i));
                line_start += line.len();
            }
            boundaries.push(text.len());
            for off in (0..=text.len()).filter(|&o| text.is_char_boundary(o)) {
                let next = boundaries.iter().copied().find(|&b| b > off).unwrap_or(text.len());
                let prev = boundaries.iter().copied().rev().find(|&b| b < off).unwrap_or(0);
                let at = boundaries.iter().copied().rev().find(|&b| b <= off).unwrap_or(0);
                assert_eq!(pt.next_grapheme_boundary(off), next, "next from {off}");
                assert_eq!(pt.prev_grapheme_boundary(off), prev, "prev from {off}");
                if off < text.len() {
                    assert_eq!(pt.align_to_grapheme_boundary(off), at, "align {off}");
                }
            }
        }
    }

    /// The ASCII shortcut in the display-column conversions gives the same answers as
    /// segmenting the whole line (hand-test note C3).
    #[test]
    fn display_column_conversions_match_whole_line_segmentation() {
        fn naive_to_disp(s: &str, col: usize) -> usize {
            let (mut u, mut d) = (0, 0);
            for g in s.graphemes(true) {
                let gu: usize = g.chars().map(char::len_utf16).sum();
                if u + gu > col {
                    break;
                }
                u += gu;
                d += grapheme_display_width(g);
                if u == col {
                    break;
                }
            }
            d
        }
        fn naive_from_disp(s: &str, target: usize) -> usize {
            let (mut u, mut d) = (0, 0);
            for g in s.graphemes(true) {
                let gw = grapheme_display_width(g);
                if d + gw > target {
                    break;
                }
                d += gw;
                u += g.chars().map(char::len_utf16).sum::<usize>();
            }
            u
        }
        fn naive_from_x(s: &str, x: f32) -> usize {
            let (mut u, mut d) = (0, 0);
            for g in s.graphemes(true) {
                let gw = grapheme_display_width(g);
                if x < d as f32 + gw as f32 * 0.5 {
                    break;
                }
                d += gw;
                u += g.chars().map(char::len_utf16).sum::<usize>();
            }
            u
        }
        let samples = [
            "plain ascii text",
            "e\u{301}x a\u{308}\u{301}b",
            "\tab\u{1}\u{7f}c\u{65e5}\u{672c}d",
            "\u{1F1EF}\u{1F1F5}\u{1F1FA}\u{1F1F8}q\u{1F468}\u{200D}\u{1F469}z",
            "k\u{0915}\u{094D}\u{0937}m\u{200B}n",
            "",
        ];
        for s in samples {
            let total_u16: usize = s.chars().map(char::len_utf16).sum();
            for col in 0..=total_u16 + 2 {
                let to_disp = utf16_col_to_display_col(s, col);
                assert_eq!(to_disp, naive_to_disp(s, col), "{s:?} col {col}");
                let from_disp = display_col_to_utf16_col(s, col);
                assert_eq!(from_disp, naive_from_disp(s, col), "{s:?} disp {col}");
            }
            for tenth in 0..((total_u16 + 3) * 10) {
                let x = tenth as f32 / 10.0;
                assert_eq!(display_x_col_to_utf16_col(s, x), naive_from_x(s, x), "{s:?} x {x}");
            }
        }
    }

    #[test]
    fn utf16_columns_convert_in_place() {
        let text = "ab\u{1F980}c\u{e9}\r\nx\u{65e5}y\n";
        let pt = PieceTable::from_str(text);
        assert_eq!(pt.offset_to_position(0), (0, 0));
        assert_eq!(pt.offset_to_position(2), (0, 2));
        assert_eq!(pt.offset_to_position(6), (0, 4));
        assert_eq!(pt.offset_to_position(9), (0, 6));
        assert_eq!(pt.offset_to_position(10), (0, 6));
        assert_eq!(pt.offset_to_position(11), (1, 0));
        assert_eq!(pt.offset_to_position(15), (1, 2));
        assert_eq!(pt.position_to_offset(0, 3), 2); // inside the surrogate pair
        assert_eq!(pt.position_to_offset(0, 4), 6);
        assert_eq!(pt.position_to_offset(0, 99), 9);
        assert_eq!(pt.position_to_offset(1, 2), 15);
        assert_eq!(pt.position_to_offset(1, 99), 16);
        assert_eq!(utf16_col_to_byte_offset("abc", 2), 2);
        assert_eq!(utf16_col_to_byte_offset("abc", 9), 3);
        assert_eq!(utf16_col_to_byte_offset("a\u{e9}b", 2), 3);
        assert_eq!(byte_offset_to_utf16_col("a\u{1F980}b", 5), 3);
        assert_eq!(utf16_len_of_utf8("a\u{1F980}\u{65e5}".as_bytes()), 4);
    }
}
