//! Font metrics, role resolution, CSS font-family parsing, and text measurement traits.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Default line-height multiplier on macOS when `lineHeight` is `0` (auto).
pub const GOLDEN_LINE_HEIGHT_RATIO_MACOS: f32 = 1.5;
/// Default line-height multiplier on Windows and Linux when `lineHeight` is `0` (auto).
pub const GOLDEN_LINE_HEIGHT_RATIO_DEFAULT: f32 = 1.35;
/// Default font size (logical px) for proportional workbench chrome UI.
pub const UI_FONT_SIZE_DEFAULT: f32 = 13.0;
/// Default font size (logical px) for editors.
pub const EDITOR_FONT_SIZE_DEFAULT: f32 = 14.0;
/// Default font size (logical px) for the integrated terminal.
pub const TERMINAL_FONT_SIZE_DEFAULT: f32 = 14.0;

fn default_font_weight() -> u16 {
    400
}

/// Configured font ligature behaviour (`editor.fontLigatures`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FontLigatures {
    #[default]
    Disabled,
    Enabled,
    Custom(String),
}

/// Compute VS Code's auto line-height ratio for the current OS.
pub fn golden_line_height_ratio() -> f32 {
    if cfg!(target_os = "macos") {
        GOLDEN_LINE_HEIGHT_RATIO_MACOS
    } else {
        GOLDEN_LINE_HEIGHT_RATIO_DEFAULT
    }
}

/// Apply VS Code's `lineHeight` rule for an explicit platform flag (`is_macos`):
/// - `<= 0` (or non-finite): auto (`1.5 * font_size` on macOS, `1.35 * font_size` elsewhere)
/// - `< 8`: multiplier (`line_height * font_size`)
/// - `>= 8`: pixel value directly
pub fn compute_line_height_for_platform(font_size: f32, raw_line_height: f32, is_macos: bool) -> f32 {
    let safe_size = if font_size.is_finite() && font_size > 0.0 {
        font_size
    } else {
        EDITOR_FONT_SIZE_DEFAULT
    };
    let resolved = if !raw_line_height.is_finite() || raw_line_height <= 0.0 {
        let ratio = if is_macos {
            GOLDEN_LINE_HEIGHT_RATIO_MACOS
        } else {
            GOLDEN_LINE_HEIGHT_RATIO_DEFAULT
        };
        safe_size * ratio
    } else if raw_line_height < 8.0 {
        safe_size * raw_line_height
    } else {
        raw_line_height
    };
    resolved.round().max(1.0)
}

/// Apply VS Code's `lineHeight` rule for the current OS.
pub fn compute_line_height(font_size: f32, raw_line_height: f32) -> f32 {
    compute_line_height_for_platform(font_size, raw_line_height, cfg!(target_os = "macos"))
}

/// Parse a comma-separated CSS-style `font-family` list, stripping `'...'` or `"..."` quotes,
/// supporting escaped quotes (`\'`, `\"`), and collapsing redundant unquoted whitespace.
pub fn parse_font_family_list(spec: &str) -> Vec<String> {
    let mut families = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    let mut escape = false;

    for ch in spec.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }
        match in_quote {
            Some(_) if ch == '\\' => {
                escape = true;
            }
            Some(q) if ch == q => {
                in_quote = None;
                current.push(ch);
            }
            Some(_) => current.push(ch),
            None if ch == '\'' || ch == '"' => {
                in_quote = Some(ch);
                current.push(ch);
            }
            None if ch == ',' => {
                if let Some(clean) = clean_css_family_entry(&current) {
                    families.push(clean);
                }
                current.clear();
            }
            None => current.push(ch),
        }
    }
    if let Some(clean) = clean_css_family_entry(&current) {
        families.push(clean);
    }
    families
}

fn clean_css_family_entry(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let was_quoted = trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')));
    let unquoted = if was_quoted {
        trimmed[1..trimmed.len() - 1].trim()
    } else if trimmed.starts_with('\'') || trimmed.starts_with('"') {
        // Tolerate an unclosed leading quote gracefully.
        trimmed[1..].trim()
    } else {
        trimmed
    };
    if unquoted.is_empty() {
        return None;
    }
    if was_quoted {
        Some(unquoted.to_string())
    } else {
        let collapsed: String = unquoted.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            None
        } else {
            Some(collapsed)
        }
    }
}

/// CSS generic font family categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GenericFontFamily {
    Monospace,
    SansSerif,
    Serif,
    Cursive,
    Fantasy,
}

/// Result of resolving a CSS `font-family` fallback chain against installed font families.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResolvedFontFamily {
    Named(String),
    Generic(GenericFontFamily),
}

/// Recognize CSS generic font-family keywords (including `ui-monospace`, `system-ui`, etc.).
pub fn parse_generic_font_family(name: &str) -> Option<GenericFontFamily> {
    match name.trim().to_ascii_lowercase().as_str() {
        "monospace" | "ui-monospace" => Some(GenericFontFamily::Monospace),
        "sans-serif" | "ui-sans-serif" | "system-ui" | "-apple-system" | "blinkmacsystemfont" => {
            Some(GenericFontFamily::SansSerif)
        }
        "serif" | "ui-serif" => Some(GenericFontFamily::Serif),
        "cursive" => Some(GenericFontFamily::Cursive),
        "fantasy" => Some(GenericFontFamily::Fantasy),
        _ => None,
    }
}

/// Resolve a CSS comma-separated `font-family` fallback chain by trying each specific family
/// against `find_installed` in order before falling back to any declared CSS generic family
/// (or [`GenericFontFamily::Monospace`] if none match).
pub fn resolve_font_family_chain<F>(spec: &str, mut find_installed: F) -> ResolvedFontFamily
where
    F: FnMut(&str) -> Option<String>,
{
    let candidates = parse_font_family_list(spec);
    for candidate in candidates {
        if let Some(generic) = parse_generic_font_family(&candidate) {
            return ResolvedFontFamily::Generic(generic);
        }
        if let Some(exact) = find_installed(&candidate) {
            return ResolvedFontFamily::Named(exact);
        }
    }
    ResolvedFontFamily::Generic(GenericFontFamily::Monospace)
}

/// Parse `fontWeight` from a string (`"normal"`, `"bold"`, `"500"`).
pub fn parse_font_weight_str(spec: &str) -> u16 {
    let normalized = spec.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "normal" => 400,
        "bold" => 700,
        other => other
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v.round().clamp(100.0, 1000.0) as u16)
            .unwrap_or(400),
    }
}

/// Parse `fontWeight` from a JSON config value (string or number).
pub fn parse_font_weight_value(val: &Value) -> u16 {
    match val {
        Value::Number(n) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|v| v.round().clamp(100.0, 1000.0) as u16)
            .unwrap_or(400),
        Value::String(s) => parse_font_weight_str(s),
        _ => 400,
    }
}

/// Parse `editor.fontLigatures` from boolean or CSS feature-settings string.
pub fn parse_font_ligatures_value(val: &Value) -> FontLigatures {
    match val {
        Value::Bool(true) => FontLigatures::Enabled,
        Value::Bool(false) => FontLigatures::Disabled,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("false")
                || trimmed.eq_ignore_ascii_case("off")
                || trimmed.eq_ignore_ascii_case("normal")
            {
                FontLigatures::Disabled
            } else if trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("on") {
                FontLigatures::Enabled
            } else {
                FontLigatures::Custom(trimmed.to_string())
            }
        }
        _ => FontLigatures::Disabled,
    }
}

/// Parse CSS `font-feature-settings` entries (`"'ss01', 'liga' 0, 'calt' 1"`) into `(tag, value)` pairs.
pub fn parse_css_font_features(spec: &str) -> Vec<([u8; 4], u32)> {
    let mut features = Vec::new();
    for entry in spec.split(',') {
        let mut parts = entry.split_whitespace();
        let Some(raw_tag) = parts.next() else {
            continue;
        };
        let Some(tag_str) = clean_css_family_entry(raw_tag) else {
            continue;
        };
        let tag_bytes = tag_str.as_bytes();
        if tag_bytes.len() != 4 || !tag_str.is_ascii() {
            continue;
        }
        let val = match parts.next() {
            None => 1,
            Some(v) if v.eq_ignore_ascii_case("on") => 1,
            Some(v) if v.eq_ignore_ascii_case("off") => 0,
            Some(v) => v.parse::<u32>().unwrap_or(1),
        };
        let mut tag = [0u8; 4];
        tag.copy_from_slice(tag_bytes);
        features.push((tag, val));
    }
    features
}

/// Default proportional UI font-family list for the given OS name (`"windows"`, `"macos"`, etc.).
pub fn default_ui_font_family_for(os: &str) -> &'static str {
    match os {
        "windows" => "\"Segoe UI\", \"Segoe UI Variable\", Arial, sans-serif",
        "macos" => "\".AppleSystemUIFont\", \"SF Pro Text\", \"Helvetica Neue\", sans-serif",
        _ => "\"Ubuntu\", \"Noto Sans\", \"DejaVu Sans\", \"Liberation Sans\", sans-serif",
    }
}

/// Default monospace editor/terminal font-family list for the given OS name.
pub fn default_monospace_font_family_for(os: &str) -> &'static str {
    match os {
        "windows" => "Consolas, \"Cascadia Mono\", \"Courier New\", monospace",
        "macos" => "Menlo, Monaco, \"Courier New\", monospace",
        _ => "\"Droid Sans Mono\", \"DejaVu Sans Mono\", \"Liberation Mono\", \"Ubuntu Mono\", \"Noto Sans Mono\", monospace",
    }
}

/// Default proportional workbench UI font-family list for the current host OS.
pub fn default_ui_font_family() -> &'static str {
    default_ui_font_family_for(std::env::consts::OS)
}

/// Default monospace editor and terminal font-family list for the current host OS.
pub fn default_monospace_font_family() -> &'static str {
    default_monospace_font_family_for(std::env::consts::OS)
}

/// Styling parameters passed when measuring a run through [`TextMeasurer`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextMeasureSpec<'a> {
    pub font_family: &'a str,
    pub font_size: f32,
    pub line_height: f32,
    pub font_weight: u16,
    pub letter_spacing: f32,
    pub font_ligatures: &'a FontLigatures,
    pub bold: bool,
    pub italic: bool,
    pub tab_size: usize,
}

/// Ungated abstraction for measuring text widths, line offsets, and hit-test columns.
///
/// The headless default reproduces fixed-grid character arithmetic for deterministic tests,
/// while desktop builds provide a `cosmic-text` implementation sharing the renderer's fonts.
pub trait TextMeasurer: Send + Sync + std::fmt::Debug {
    /// Returns `true` when this measurer assumes uniform fixed-cell widths without font shaping.
    fn is_fixed_grid(&self) -> bool {
        false
    }

    /// Measure the horizontal advance width of a single-line `text` run.
    fn measure_text(&self, text: &str, font: &FontMetrics, spec: &TextMeasureSpec<'_>) -> f32;

    /// Measure the pixel X offset of `byte_end` on a single `line`, accounting for tabs,
    /// wide/CJK/emoji glyphs, kerning, ligatures, and BiDi/RTL visual reordering.
    fn measure_line_prefix_width(
        &self,
        line: &str,
        byte_end: usize,
        font: &FontMetrics,
        tab_size: usize,
    ) -> f32;

    /// Measure the total visual advance width of a full single `line` (always `>= 0`, even for
    /// pure-RTL lines where caret X at `line.len()` is on the left edge).
    fn measure_line_full_width(&self, line: &str, font: &FontMetrics, tab_size: usize) -> f32 {
        self.measure_line_prefix_width(line, line.len(), font, tab_size)
    }

    /// Hit-test a horizontal offset `rel_x` from column 0 on `line`, returning a UTF-16
    /// code-unit column. When `round` is true, snaps to the nearest grapheme boundary.
    fn hit_test_line_utf16(
        &self,
        line: &str,
        rel_x: f32,
        font: &FontMetrics,
        tab_size: usize,
        round: bool,
    ) -> usize;

    /// Measure the nominal advance width of a representative monospace digit (`'0'`).
    fn nominal_char_width(&self, font: &FontMetrics) -> f32 {
        let spec = font.as_measure_spec(4);
        let measured = self.measure_text("0", font, &spec);
        if measured.is_finite() && measured > 0.0 {
            measured
        } else {
            font.char_width
        }
    }
}

/// Cloneable handle to a [`TextMeasurer`] stored on [`FontMetrics`].
#[derive(Clone, Debug)]
pub struct SharedTextMeasurer(Arc<dyn TextMeasurer>);

impl SharedTextMeasurer {
    pub fn new<M: TextMeasurer + 'static>(measurer: M) -> Self {
        Self(Arc::new(measurer))
    }

    pub fn from_arc(measurer: Arc<dyn TextMeasurer>) -> Self {
        Self(measurer)
    }

    pub fn is_fixed_grid(&self) -> bool {
        self.0.is_fixed_grid()
    }

    pub fn as_arc(&self) -> &Arc<dyn TextMeasurer> {
        &self.0
    }
}

impl std::ops::Deref for SharedTextMeasurer {
    type Target = dyn TextMeasurer;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl PartialEq for SharedTextMeasurer {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Default for SharedTextMeasurer {
    fn default() -> Self {
        headless_text_measurer()
    }
}

/// Code lines longer than this many bytes are shaped only up to here; the rest counts one
/// character width per UTF-16 unit. Matches the editor's `editor.stopRenderingLineAfter`
/// cut-off (text past it is not drawn), and keeps cursor moves in megabyte-long lines cheap.
pub const MEASURE_LINE_EXACTLY_UP_TO_BYTES: usize = 10_000;

/// `(shown, rest)` for a code line past [`MEASURE_LINE_EXACTLY_UP_TO_BYTES`].
fn split_long_code_line(line: &str) -> Option<(&str, &str)> {
    if line.len() <= MEASURE_LINE_EXACTLY_UP_TO_BYTES {
        return None;
    }
    Some(line.split_at(clamp_to_char_boundary_floor(line, MEASURE_LINE_EXACTLY_UP_TO_BYTES)))
}

/// UTF-16 length of `s`, counted from its UTF-8 lead bytes.
fn utf16_units(s: &str) -> usize {
    s.bytes()
        .map(|b| usize::from(b & 0xC0 != 0x80) + usize::from(b >= 0xF0))
        .sum()
}

/// Deterministic headless measurer reproducing fixed-grid character metrics.
#[derive(Debug, Default)]
pub struct HeadlessTextMeasurer;

fn clamp_to_char_boundary_floor(s: &str, byte_idx: usize) -> usize {
    let mut clamped = byte_idx.min(s.len());
    while clamped > 0 && !s.is_char_boundary(clamped) {
        clamped -= 1;
    }
    clamped
}

fn is_emoji_or_symbol_wide(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1F1E6..=0x1F1FF | 0x1F300..=0x1FAFF | 0x2600..=0x27BF
    )
}

fn headless_grapheme_display_width(g: &str) -> usize {
    if g.is_ascii() {
        1
    } else if g.chars().any(is_emoji_or_symbol_wide) {
        2
    } else {
        UnicodeWidthStr::width(g).max(1)
    }
}

fn headless_prefix_display_cols(s: &str, tab_size: usize) -> usize {
    let tab_w = tab_size.max(1);
    let mut col = 0usize;
    for g in UnicodeSegmentation::graphemes(s, true) {
        if g == "\t" {
            col = (col / tab_w + 1) * tab_w;
        } else {
            col += headless_grapheme_display_width(g);
        }
    }
    col
}

/// Resolved paragraph or run text direction (Unicode UAX #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextDirection {
    #[default]
    Ltr,
    Rtl,
}

impl TextDirection {
    pub fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }
}

/// Caret affinity at directional run boundaries where a single logical offset maps to two
/// visual positions (leading edge of the following character vs trailing edge of the preceding one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaretAffinity {
    /// Attach caret to the following logical character (`byte_start == offset`).
    #[default]
    Downstream,
    /// Attach caret to the preceding logical character (`byte_end == offset`).
    Upstream,
}

/// One visually ordered directional run on a single line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiVisualRun {
    /// Logical UTF-8 byte range in the source line.
    pub byte_range: Range<usize>,
    /// UAX #9 embedding level (even = LTR, odd = RTL).
    pub level: u8,
    pub direction: TextDirection,
}

/// One extended grapheme cluster in visual left-to-right display order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiGraphemeSlot {
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    pub utf16_start: usize,
    pub utf16_end: usize,
    pub visual_col_start: usize,
    pub visual_col_end: usize,
    pub direction: TextDirection,
    pub level: u8,
}

/// Result of click hit-testing a visual X offset on a BiDi/RTL line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BidiHitTestResult {
    pub byte_offset: usize,
    pub char_offset: usize,
    pub utf16_col: usize,
    pub visual_col: usize,
    pub direction: TextDirection,
}

/// Fast check for whether `line` contains any non-ASCII characters that could trigger RTL reordering.
#[inline]
pub fn line_may_have_rtl(line: &str) -> bool {
    !line.is_ascii()
}

/// Complete Unicode UAX #9 BiDi visual layout and logical↔visual mapping for a single line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiLineLayout {
    pub base_direction: TextDirection,
    pub has_rtl: bool,
    pub visual_runs: Vec<BidiVisualRun>,
    pub slots: Vec<BidiGraphemeSlot>,
    total_visual_cols: usize,
    line_len_bytes: usize,
    line_len_chars: usize,
    line_len_utf16: usize,
}

impl BidiLineLayout {
    /// Analyze a single `line` using Unicode UAX #9 (`unicode-bidi`).
    /// When `base_direction` is `None`, paragraph direction is auto-detected from the first
    /// strong directional character (defaulting to LTR).
    pub fn analyze(line: &str, base_direction: Option<TextDirection>) -> Self {
        Self::analyze_with_tab_size(line, base_direction, 4)
    }

    /// Analyze a single `line` with explicit `tab_size` for visual display column calculation.
    pub fn analyze_with_tab_size(
        line: &str,
        base_direction: Option<TextDirection>,
        tab_size: usize,
    ) -> Self {
        let tab_w = tab_size.max(1);
        let line_len_bytes = line.len();
        let line_len_chars = line.chars().count();
        let line_len_utf16 = line.encode_utf16().count();

        if line.is_empty() {
            return Self {
                base_direction: base_direction.unwrap_or(TextDirection::Ltr),
                has_rtl: false,
                visual_runs: Vec::new(),
                slots: Vec::new(),
                total_visual_cols: 0,
                line_len_bytes: 0,
                line_len_chars: 0,
                line_len_utf16: 0,
            };
        }

        // Precompute byte -> (char_offset, utf16_offset) lookup for char boundaries.
        let mut byte_to_offsets: Vec<(usize, usize, usize)> = Vec::with_capacity(line_len_chars + 1);
        let mut u16_idx = 0usize;
        for (c_idx, (b_idx, ch)) in line.char_indices().enumerate() {
            byte_to_offsets.push((b_idx, c_idx, u16_idx));
            u16_idx += ch.len_utf16();
        }
        byte_to_offsets.push((line_len_bytes, line_len_chars, line_len_utf16));

        let lookup_offsets = |byte_idx: usize| -> (usize, usize) {
            match byte_to_offsets.binary_search_by_key(&byte_idx, |&(b, _, _)| b) {
                Ok(pos) => (byte_to_offsets[pos].1, byte_to_offsets[pos].2),
                Err(pos) => {
                    let clamped = pos.min(byte_to_offsets.len() - 1);
                    (byte_to_offsets[clamped].1, byte_to_offsets[clamped].2)
                }
            }
        };

        let explicit_level = base_direction.map(|d| match d {
            TextDirection::Ltr => Level::ltr(),
            TextDirection::Rtl => Level::rtl(),
        });

        let bidi_info = BidiInfo::new(line, explicit_level);
        let has_rtl = bidi_info.has_rtl() || base_direction == Some(TextDirection::Rtl);

        let (resolved_base_dir, visual_runs) = if let Some(para) = bidi_info.paragraphs.first() {
            let para_dir = if para.level.is_rtl() {
                TextDirection::Rtl
            } else {
                TextDirection::Ltr
            };
            let (levels, runs) = bidi_info.visual_runs(para, 0..line_len_bytes);
            let mapped = runs
                .into_iter()
                .filter(|r| !r.is_empty())
                .map(|r| {
                    let lvl = levels.get(r.start).copied().unwrap_or(para.level);
                    BidiVisualRun {
                        byte_range: r,
                        level: lvl.number(),
                        direction: if lvl.is_rtl() {
                            TextDirection::Rtl
                        } else {
                            TextDirection::Ltr
                        },
                    }
                })
                .collect::<Vec<_>>();
            (para_dir, mapped)
        } else {
            let dir = base_direction.unwrap_or(TextDirection::Ltr);
            let lvl = if dir.is_rtl() { 1 } else { 0 };
            (
                dir,
                vec![BidiVisualRun {
                    byte_range: 0..line_len_bytes,
                    level: lvl,
                    direction: dir,
                }],
            )
        };

        let mut slots = Vec::new();
        let mut visual_col = 0usize;
        for run in &visual_runs {
            let slice = &line[run.byte_range.clone()];
            let mut run_graphemes: Vec<(usize, &str)> =
                UnicodeSegmentation::grapheme_indices(slice, true)
                    .map(|(rel_b, g)| (run.byte_range.start + rel_b, g))
                    .collect();
            if run.direction.is_rtl() {
                run_graphemes.reverse();
            }
            for (b_start, g) in run_graphemes {
                let b_end = b_start + g.len();
                let (char_start, utf16_start) = lookup_offsets(b_start);
                let (char_end, utf16_end) = lookup_offsets(b_end);
                let gw = if g == "\t" {
                    (visual_col / tab_w + 1) * tab_w - visual_col
                } else {
                    headless_grapheme_display_width(g)
                };
                let next_col = visual_col + gw;
                slots.push(BidiGraphemeSlot {
                    byte_start: b_start,
                    byte_end: b_end,
                    char_start,
                    char_end,
                    utf16_start,
                    utf16_end,
                    visual_col_start: visual_col,
                    visual_col_end: next_col,
                    direction: run.direction,
                    level: run.level,
                });
                visual_col = next_col;
            }
        }

        Self {
            base_direction: resolved_base_dir,
            has_rtl,
            visual_runs,
            slots,
            total_visual_cols: visual_col,
            line_len_bytes,
            line_len_chars,
            line_len_utf16,
        }
    }

    pub fn total_visual_cols(&self) -> usize {
        self.total_visual_cols
    }

    /// Reconstruct the visual left-to-right grapheme sequence of `line`.
    pub fn visual_text(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        for slot in &self.slots {
            if slot.byte_end <= line.len() && slot.byte_start <= slot.byte_end {
                out.push_str(&line[slot.byte_start..slot.byte_end]);
            }
        }
        out
    }

    /// Map a logical UTF-8 byte offset to a visual display column (using downstream affinity).
    pub fn logical_to_visual_col(&self, logical_byte: usize) -> usize {
        self.logical_to_visual_col_with_affinity(logical_byte, CaretAffinity::Downstream)
    }

    /// Map a logical UTF-8 byte offset to a visual display column with explicit boundary affinity.
    pub fn logical_to_visual_col_with_affinity(
        &self,
        logical_byte: usize,
        affinity: CaretAffinity,
    ) -> usize {
        if self.slots.is_empty() {
            return 0;
        }
        let target = logical_byte.min(self.line_len_bytes);

        // If offset falls strictly inside a multi-byte grapheme cluster, snap to its leading edge.
        if let Some(inside) = self
            .slots
            .iter()
            .find(|s| s.byte_start < target && target < s.byte_end)
        {
            return if inside.direction.is_rtl() {
                inside.visual_col_end
            } else {
                inside.visual_col_start
            };
        }

        let leading_of_next = self.slots.iter().find(|s| s.byte_start == target).map(|s| {
            if s.direction.is_rtl() {
                s.visual_col_end
            } else {
                s.visual_col_start
            }
        });
        let trailing_of_prev = self.slots.iter().find(|s| s.byte_end == target).map(|s| {
            if s.direction.is_rtl() {
                s.visual_col_start
            } else {
                s.visual_col_end
            }
        });

        match affinity {
            CaretAffinity::Downstream => leading_of_next.or(trailing_of_prev).unwrap_or_else(|| {
                if self.base_direction.is_rtl() {
                    0
                } else {
                    self.total_visual_cols
                }
            }),
            CaretAffinity::Upstream => trailing_of_prev.or(leading_of_next).unwrap_or_else(|| {
                if self.base_direction.is_rtl() {
                    0
                } else {
                    self.total_visual_cols
                }
            }),
        }
    }

    /// Map a visual display column to its logical UTF-8 byte offset.
    pub fn visual_to_logical_byte(&self, visual_col: usize) -> usize {
        self.visual_to_logical_slot_boundary(visual_col).0
    }

    /// Map a visual display column to its logical Unicode scalar (`char`) offset.
    pub fn visual_to_logical_char(&self, visual_col: usize) -> usize {
        self.visual_to_logical_slot_boundary(visual_col).1
    }

    /// Map a visual display column to `(byte_offset, char_offset, utf16_col, direction)`.
    fn visual_to_logical_slot_boundary(
        &self,
        visual_col: usize,
    ) -> (usize, usize, usize, TextDirection) {
        if self.slots.is_empty() {
            return (0, 0, 0, self.base_direction);
        }
        if visual_col == 0 {
            let first = &self.slots[0];
            return if first.direction.is_rtl() {
                (first.byte_end, first.char_end, first.utf16_end, first.direction)
            } else {
                (
                    first.byte_start,
                    first.char_start,
                    first.utf16_start,
                    first.direction,
                )
            };
        }
        if visual_col >= self.total_visual_cols {
            let last = self.slots.last().expect("non-empty");
            return if last.direction.is_rtl() {
                (
                    last.byte_start,
                    last.char_start,
                    last.utf16_start,
                    last.direction,
                )
            } else {
                (last.byte_end, last.char_end, last.utf16_end, last.direction)
            };
        }
        for slot in &self.slots {
            if visual_col >= slot.visual_col_start && visual_col < slot.visual_col_end {
                return if slot.direction.is_rtl() {
                    (slot.byte_end, slot.char_end, slot.utf16_end, slot.direction)
                } else {
                    (
                        slot.byte_start,
                        slot.char_start,
                        slot.utf16_start,
                        slot.direction,
                    )
                };
            }
        }
        (
            self.line_len_bytes,
            self.line_len_chars,
            self.line_len_utf16,
            self.base_direction,
        )
    }

    /// Compute horizontal visual spans `[x_start, x_end]` for each visual slot using `font`.
    fn slot_pixel_spans(&self, line: &str, font: &FontMetrics, tab_size: usize) -> Vec<(f32, f32)> {
        if self.slots.is_empty() || !font.is_finite() {
            return Vec::new();
        }
        if font.is_fixed_grid() {
            return self
                .slots
                .iter()
                .map(|s| {
                    (
                        s.visual_col_start as f32 * font.char_width,
                        s.visual_col_end as f32 * font.char_width,
                    )
                })
                .collect();
        }
        let spec = font.as_measure_spec(tab_size);
        let mut x = 0.0_f32;
        let mut spans = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let g = &line[slot.byte_start..slot.byte_end];
            let w = if g == "\t" {
                let cols = (slot.visual_col_end - slot.visual_col_start).max(1);
                cols as f32 * font.char_width
            } else {
                let measured = font.measurer.measure_text(g, font, &spec);
                if measured.is_finite() && measured > 0.0 {
                    measured
                } else {
                    (slot.visual_col_end - slot.visual_col_start) as f32 * font.char_width
                }
            };
            spans.push((x, x + w));
            x += w;
        }
        spans
    }

    /// Compute the visual caret X coordinate for `logical_byte` on `line` (downstream affinity).
    pub fn caret_x(
        &self,
        line: &str,
        logical_byte: usize,
        font: &FontMetrics,
        tab_size: usize,
    ) -> f32 {
        self.caret_x_with_affinity(line, logical_byte, CaretAffinity::Downstream, font, tab_size)
    }

    /// Compute the visual caret X coordinate for `logical_byte` with explicit directional affinity.
    pub fn caret_x_with_affinity(
        &self,
        line: &str,
        logical_byte: usize,
        affinity: CaretAffinity,
        font: &FontMetrics,
        tab_size: usize,
    ) -> f32 {
        if self.slots.is_empty() || !font.is_finite() {
            return 0.0;
        }
        if font.is_fixed_grid() {
            let vcol = self.logical_to_visual_col_with_affinity(logical_byte, affinity);
            return vcol as f32 * font.char_width;
        }

        let spans = self.slot_pixel_spans(line, font, tab_size);
        let total_w = spans.last().map_or(0.0, |&(_, end)| end);
        let target = logical_byte.min(self.line_len_bytes);

        if let Some((idx, inside)) = self
            .slots
            .iter()
            .enumerate()
            .find(|(_, s)| s.byte_start < target && target < s.byte_end)
        {
            return if inside.direction.is_rtl() {
                spans[idx].1
            } else {
                spans[idx].0
            };
        }

        let leading = self
            .slots
            .iter()
            .enumerate()
            .find(|(_, s)| s.byte_start == target)
            .map(|(i, s)| if s.direction.is_rtl() { spans[i].1 } else { spans[i].0 });
        let trailing = self
            .slots
            .iter()
            .enumerate()
            .find(|(_, s)| s.byte_end == target)
            .map(|(i, s)| if s.direction.is_rtl() { spans[i].0 } else { spans[i].1 });

        match affinity {
            CaretAffinity::Downstream => leading.or(trailing).unwrap_or_else(|| {
                if self.base_direction.is_rtl() {
                    0.0
                } else {
                    total_w
                }
            }),
            CaretAffinity::Upstream => trailing.or(leading).unwrap_or_else(|| {
                if self.base_direction.is_rtl() {
                    0.0
                } else {
                    total_w
                }
            }),
        }
    }

    /// Hit-test visual X coordinate `rel_x` on `line`, returning logical byte/char/UTF-16 offsets.
    pub fn hit_test_x(
        &self,
        line: &str,
        rel_x: f32,
        font: &FontMetrics,
        tab_size: usize,
        round: bool,
    ) -> BidiHitTestResult {
        if self.slots.is_empty() || !font.is_finite() {
            return BidiHitTestResult {
                byte_offset: 0,
                char_offset: 0,
                utf16_col: 0,
                visual_col: 0,
                direction: self.base_direction,
            };
        }
        let spans = self.slot_pixel_spans(line, font, tab_size);
        let total_w = spans.last().map_or(0.0, |&(_, end)| end);

        if !rel_x.is_finite() || rel_x <= 0.0 {
            let first = &self.slots[0];
            return if first.direction.is_rtl() {
                BidiHitTestResult {
                    byte_offset: first.byte_end,
                    char_offset: first.char_end,
                    utf16_col: first.utf16_end,
                    visual_col: 0,
                    direction: first.direction,
                }
            } else {
                BidiHitTestResult {
                    byte_offset: first.byte_start,
                    char_offset: first.char_start,
                    utf16_col: first.utf16_start,
                    visual_col: 0,
                    direction: first.direction,
                }
            };
        }

        if rel_x >= total_w {
            let last = self.slots.last().expect("non-empty");
            return if last.direction.is_rtl() {
                BidiHitTestResult {
                    byte_offset: last.byte_start,
                    char_offset: last.char_start,
                    utf16_col: last.utf16_start,
                    visual_col: self.total_visual_cols,
                    direction: last.direction,
                }
            } else {
                BidiHitTestResult {
                    byte_offset: last.byte_end,
                    char_offset: last.char_end,
                    utf16_col: last.utf16_end,
                    visual_col: self.total_visual_cols,
                    direction: last.direction,
                }
            };
        }

        for (slot, &(sx, ex)) in self.slots.iter().zip(spans.iter()) {
            if rel_x <= ex {
                let threshold = if round { (sx + ex) * 0.5 } else { ex };
                let pick_left_edge = rel_x < threshold;
                return match (slot.direction, pick_left_edge) {
                    (TextDirection::Ltr, true) => BidiHitTestResult {
                        byte_offset: slot.byte_start,
                        char_offset: slot.char_start,
                        utf16_col: slot.utf16_start,
                        visual_col: slot.visual_col_start,
                        direction: TextDirection::Ltr,
                    },
                    (TextDirection::Ltr, false) => BidiHitTestResult {
                        byte_offset: slot.byte_end,
                        char_offset: slot.char_end,
                        utf16_col: slot.utf16_end,
                        visual_col: slot.visual_col_end,
                        direction: TextDirection::Ltr,
                    },
                    // In RTL, left visual edge = logical end; right visual edge = logical start.
                    (TextDirection::Rtl, true) => BidiHitTestResult {
                        byte_offset: slot.byte_end,
                        char_offset: slot.char_end,
                        utf16_col: slot.utf16_end,
                        visual_col: slot.visual_col_start,
                        direction: TextDirection::Rtl,
                    },
                    (TextDirection::Rtl, false) => BidiHitTestResult {
                        byte_offset: slot.byte_start,
                        char_offset: slot.char_start,
                        utf16_col: slot.utf16_start,
                        visual_col: slot.visual_col_end,
                        direction: TextDirection::Rtl,
                    },
                };
            }
        }

        let last = self.slots.last().expect("non-empty");
        BidiHitTestResult {
            byte_offset: if last.direction.is_rtl() {
                last.byte_start
            } else {
                last.byte_end
            },
            char_offset: if last.direction.is_rtl() {
                last.char_start
            } else {
                last.char_end
            },
            utf16_col: if last.direction.is_rtl() {
                last.utf16_start
            } else {
                last.utf16_end
            },
            visual_col: self.total_visual_cols,
            direction: last.direction,
        }
    }
}

impl TextMeasurer for HeadlessTextMeasurer {
    fn is_fixed_grid(&self) -> bool {
        true
    }

    fn measure_text(&self, text: &str, font: &FontMetrics, spec: &TextMeasureSpec<'_>) -> f32 {
        if text.is_empty() || !font.char_width.is_finite() || !spec.font_size.is_finite() {
            return 0.0;
        }
        let scale = if font.font_size.is_finite() && font.font_size > 0.0 {
            spec.font_size / font.font_size
        } else {
            1.0
        };
        let char_w = font.char_width * scale;
        text.chars().count() as f32 * char_w
    }

    fn measure_line_prefix_width(
        &self,
        line: &str,
        byte_end: usize,
        font: &FontMetrics,
        tab_size: usize,
    ) -> f32 {
        if !font.char_width.is_finite() {
            return 0.0;
        }
        let clamped = clamp_to_char_boundary_floor(line, byte_end);
        if line_may_have_rtl(line) {
            let layout = BidiLineLayout::analyze_with_tab_size(line, None, tab_size);
            if layout.has_rtl {
                return layout.caret_x(line, clamped, font, tab_size);
            }
        }
        headless_prefix_display_cols(&line[..clamped], tab_size) as f32 * font.char_width
    }

    fn measure_line_full_width(&self, line: &str, font: &FontMetrics, tab_size: usize) -> f32 {
        if !font.char_width.is_finite() || line.is_empty() {
            return 0.0;
        }
        headless_prefix_display_cols(line, tab_size) as f32 * font.char_width
    }

    fn hit_test_line_utf16(
        &self,
        line: &str,
        rel_x: f32,
        font: &FontMetrics,
        tab_size: usize,
        round: bool,
    ) -> usize {
        if line.is_empty()
            || !rel_x.is_finite()
            || !font.char_width.is_finite()
            || font.char_width <= 0.0
        {
            return 0;
        }
        if line_may_have_rtl(line) {
            let layout = BidiLineLayout::analyze_with_tab_size(line, None, tab_size);
            if layout.has_rtl {
                return layout.hit_test_x(line, rel_x, font, tab_size, round).utf16_col;
            }
        }
        if rel_x <= 0.0 {
            return 0;
        }
        let target_cols = rel_x / font.char_width;
        let tab_w = tab_size.max(1);
        let mut col = 0usize;
        let mut utf16_col = 0usize;
        for g in UnicodeSegmentation::graphemes(line, true) {
            let gw = if g == "\t" {
                (col / tab_w + 1) * tab_w - col
            } else {
                headless_grapheme_display_width(g)
            };
            let next_col = col + gw;
            if round {
                if target_cols < col as f32 + gw as f32 * 0.5 {
                    return utf16_col;
                }
            } else if target_cols < next_col as f32 {
                return utf16_col;
            }
            col = next_col;
            utf16_col += g.encode_utf16().count();
        }
        utf16_col
    }

    fn nominal_char_width(&self, font: &FontMetrics) -> f32 {
        font.char_width
    }
}

/// Shared singleton handle to [`HeadlessTextMeasurer`].
pub fn headless_text_measurer() -> SharedTextMeasurer {
    static HEADLESS: OnceLock<SharedTextMeasurer> = OnceLock::new();
    HEADLESS
        .get_or_init(|| SharedTextMeasurer::new(HeadlessTextMeasurer))
        .clone()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontMetrics {
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    pub char_width: f32,
    pub ascent: f32,
    pub descent: f32,
    #[serde(default = "default_font_weight")]
    pub font_weight: u16,
    #[serde(default)]
    pub letter_spacing: f32,
    #[serde(default)]
    pub font_ligatures: FontLigatures,
    #[serde(skip)]
    pub measurer: SharedTextMeasurer,
}

impl Default for FontMetrics {
    fn default() -> Self {
        Self::default_monospace()
    }
}

impl FontMetrics {
    pub fn new(font_family: &str, font_size: f32) -> Self {
        let char_width = (font_size * 0.6).round();
        let line_height = (font_size * 1.5).round();
        let ascent = (font_size * 0.8).round();
        let descent = line_height - ascent;

        Self {
            font_family: font_family.to_string(),
            font_size,
            line_height,
            char_width,
            ascent,
            descent,
            font_weight: 400,
            letter_spacing: 0.0,
            font_ligatures: FontLigatures::Disabled,
            measurer: headless_text_measurer(),
        }
    }

    /// Construct font metrics configured from VS Code settings (`fontFamily`, `fontSize`,
    /// `lineHeight`, `fontWeight`, `letterSpacing`, `fontLigatures`).
    pub fn from_configured(
        font_family: &str,
        font_size: f32,
        raw_line_height: f32,
        font_weight: u16,
        letter_spacing: f32,
        font_ligatures: FontLigatures,
        measurer: SharedTextMeasurer,
    ) -> Self {
        let clamped_size = if font_size.is_finite() && font_size > 0.0 {
            font_size.clamp(6.0, 100.0)
        } else {
            EDITOR_FONT_SIZE_DEFAULT
        };
        let line_height = compute_line_height(clamped_size, raw_line_height);
        let ascent = (clamped_size * 0.8).round();
        let descent = (line_height - ascent).max(1.0);
        let mut metrics = Self {
            font_family: font_family.to_string(),
            font_size: clamped_size,
            line_height,
            char_width: (clamped_size * 0.6).round().max(1.0),
            ascent,
            descent,
            font_weight: font_weight.clamp(100, 1000),
            letter_spacing: if letter_spacing.is_finite() {
                letter_spacing
            } else {
                0.0
            },
            font_ligatures,
            measurer: measurer.clone(),
        };
        if !measurer.is_fixed_grid() {
            let nominal = measurer.nominal_char_width(&metrics);
            if nominal.is_finite() && nominal > 0.0 {
                metrics.char_width = nominal;
            }
        }
        metrics
    }

    pub fn default_monospace() -> Self {
        Self::new("monospace", 14.0)
    }

    /// Default proportional system UI font at 13px for workbench chrome.
    pub fn default_ui() -> Self {
        let mut metrics = Self::new(default_ui_font_family(), UI_FONT_SIZE_DEFAULT);
        metrics.line_height = compute_line_height(UI_FONT_SIZE_DEFAULT, 0.0);
        metrics.descent = (metrics.line_height - metrics.ascent).max(1.0);
        metrics
    }

    pub fn with_line_height(mut self, line_height: f32) -> Self {
        self.line_height = line_height;
        self.descent = self.line_height - self.ascent;
        self
    }

    pub fn with_weight(mut self, weight: u16) -> Self {
        self.font_weight = weight.clamp(100, 1000);
        self
    }

    pub fn with_letter_spacing(mut self, letter_spacing: f32) -> Self {
        self.letter_spacing = if letter_spacing.is_finite() {
            letter_spacing
        } else {
            0.0
        };
        self
    }

    pub fn with_font_ligatures(mut self, ligatures: FontLigatures) -> Self {
        self.font_ligatures = ligatures;
        self
    }

    pub fn with_measurer(mut self, measurer: SharedTextMeasurer) -> Self {
        let refresh_cw = !measurer.is_fixed_grid() && self.is_finite();
        self.measurer = measurer;
        if refresh_cw {
            let cw = self.measurer.nominal_char_width(&self);
            if cw.is_finite() && cw > 0.0 {
                self.char_width = cw;
            }
        }
        self
    }

    pub fn measurer(&self) -> &SharedTextMeasurer {
        &self.measurer
    }

    pub fn is_fixed_grid(&self) -> bool {
        self.measurer.is_fixed_grid()
    }

    pub fn as_measure_spec(&self, tab_size: usize) -> TextMeasureSpec<'_> {
        TextMeasureSpec {
            font_family: &self.font_family,
            font_size: self.font_size,
            line_height: self.line_height,
            font_weight: self.font_weight,
            letter_spacing: self.letter_spacing,
            font_ligatures: &self.font_ligatures,
            bold: self.font_weight >= 600,
            italic: false,
            tab_size: tab_size.max(1),
        }
    }

    /// Return a scaled copy of these metrics for `window.zoomLevel`.
    pub fn scaled(&self, factor: f32) -> Self {
        if !factor.is_finite() || (factor - 1.0).abs() < 1e-4 {
            return self.clone();
        }
        let scaled_size = (self.font_size * factor).max(6.0);
        let scaled_lh = (self.line_height * factor).max(8.0);
        let mut out = Self {
            font_size: scaled_size,
            line_height: scaled_lh,
            char_width: (self.char_width * factor).max(4.0),
            ascent: (self.ascent * factor).max(5.0),
            descent: (self.descent * factor).max(1.0),
            letter_spacing: self.letter_spacing * factor,
            ..self.clone()
        };
        if !out.measurer.is_fixed_grid() && out.is_finite() {
            let cw = out.measurer.nominal_char_width(&out);
            if cw.is_finite() && cw > 0.0 {
                out.char_width = cw;
            }
        }
        out
    }

    /// Measure text width via the attached [`TextMeasurer`].
    pub fn text_width(&self, text: &str) -> f32 {
        let spec = self.as_measure_spec(4);
        self.measurer.measure_text(text, self, &spec)
    }

    /// Measure text width at an explicit font size via the attached [`TextMeasurer`].
    pub fn text_width_sized(&self, text: &str, font_size: f32) -> f32 {
        self.measure_styled_text(text, &self.font_family, font_size, false, false)
    }

    /// Measure text width with explicit family, size, and bold/italic styling.
    pub fn measure_styled_text(
        &self,
        text: &str,
        font_family: &str,
        font_size: f32,
        bold: bool,
        italic: bool,
    ) -> f32 {
        let spec = TextMeasureSpec {
            font_family,
            font_size,
            line_height: self.line_height,
            font_weight: if bold {
                self.font_weight.max(700)
            } else {
                self.font_weight
            },
            letter_spacing: if font_family == super::codicons::CODICON_FONT_FAMILY {
                0.0
            } else {
                self.letter_spacing
            },
            font_ligatures: &self.font_ligatures,
            bold,
            italic,
            tab_size: 4,
        };
        self.measurer.measure_text(text, self, &spec)
    }

    /// Measure the X offset from column 0 to UTF-8 `byte_end` on a single `line`, respecting
    /// tabs, wide/CJK/emoji chars, kerning, and ligatures.
    pub fn line_prefix_width(&self, line: &str, byte_end: usize, tab_size: usize) -> f32 {
        if let Some((shown, rest)) = split_long_code_line(line) {
            let byte_end = byte_end.min(line.len());
            if byte_end > shown.len() {
                let rest = &rest[..clamp_to_char_boundary_floor(rest, byte_end - shown.len())];
                return self.measurer.measure_line_full_width(shown, self, tab_size.max(1))
                    + utf16_units(rest) as f32 * self.char_width;
            }
            return self
                .measurer
                .measure_line_prefix_width(shown, byte_end, self, tab_size.max(1));
        }
        self.measurer
            .measure_line_prefix_width(line, byte_end, self, tab_size.max(1))
    }

    /// Measure the X offset from column 0 to `utf16_col` on a single `line`.
    pub fn line_utf16_col_x(&self, line: &str, utf16_col: usize, tab_size: usize) -> f32 {
        let byte_end = utf16_col_to_byte_offset(line, utf16_col);
        self.line_prefix_width(line, byte_end, tab_size)
    }

    /// Measure the full single-line advance width using code-line rules (tabs + wide/CJK + shaping).
    pub fn line_full_width(&self, line: &str, tab_size: usize) -> f32 {
        if let Some((shown, rest)) = split_long_code_line(line) {
            return self.measurer.measure_line_full_width(shown, self, tab_size.max(1))
                + utf16_units(rest) as f32 * self.char_width;
        }
        self.measurer
            .measure_line_full_width(line, self, tab_size.max(1))
    }

    /// Analyze BiDi/RTL visual runs and logical↔visual mapping for `line`.
    pub fn bidi_layout(
        &self,
        line: &str,
        base_direction: Option<TextDirection>,
        tab_size: usize,
    ) -> BidiLineLayout {
        BidiLineLayout::analyze_with_tab_size(line, base_direction, tab_size.max(1))
    }

    /// Compute the visual caret X coordinate for `logical_byte` on a possibly BiDi/RTL `line`.
    pub fn bidi_caret_x(&self, line: &str, logical_byte: usize, tab_size: usize) -> f32 {
        let layout = self.bidi_layout(line, None, tab_size);
        layout.caret_x(line, logical_byte, self, tab_size.max(1))
    }

    /// Hit-test horizontal pixel offset `rel_x` on a possibly BiDi/RTL `line`, returning full
    /// logical byte/char/UTF-16 offsets and directional metadata.
    pub fn bidi_hit_test(
        &self,
        line: &str,
        rel_x: f32,
        tab_size: usize,
        round: bool,
    ) -> BidiHitTestResult {
        let layout = self.bidi_layout(line, None, tab_size);
        layout.hit_test_x(line, rel_x, self, tab_size.max(1), round)
    }

    /// Hit-test horizontal pixel offset `rel_x` on `line`, returning the UTF-16 column.
    pub fn hit_test_line_utf16(
        &self,
        line: &str,
        rel_x: f32,
        tab_size: usize,
        round: bool,
    ) -> usize {
        if let Some((shown, rest)) = split_long_code_line(line) {
            let shown_w = self.measurer.measure_line_full_width(shown, self, tab_size.max(1));
            if rel_x.is_nan()
                || rel_x <= shown_w
                || !self.char_width.is_finite()
                || self.char_width <= 0.0
            {
                return self
                    .measurer
                    .hit_test_line_utf16(shown, rel_x, self, tab_size.max(1), round);
            }
            let cols = (rel_x - shown_w) / self.char_width;
            let cols = if round { cols.round() } else { cols.floor() };
            let rest_units = utf16_units(rest);
            return utf16_units(shown) + (cols.max(0.0) as usize).min(rest_units);
        }
        self.measurer
            .hit_test_line_utf16(line, rel_x, self, tab_size.max(1), round)
    }

    /// Truncate `text` with `"..."` so its measured width at `font_size` fits inside `max_width`.
    pub fn truncate_text_to_width(&self, text: &str, max_width: f32, font_size: f32) -> String {
        if text.is_empty() || !max_width.is_finite() || max_width <= 0.0 || !self.is_finite() {
            return String::new();
        }
        if self.text_width_sized(text, font_size) <= max_width {
            return text.to_string();
        }
        let ellipsis = "...";
        let ellipsis_w = self.text_width_sized(ellipsis, font_size);
        if max_width <= ellipsis_w {
            return ellipsis.to_string();
        }
        let budget = max_width - ellipsis_w;
        let char_indices: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
        let mut lo = 0usize;
        let mut hi = char_indices.len();
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let byte_end = if mid == char_indices.len() {
                text.len()
            } else {
                char_indices[mid]
            };
            if self.text_width_sized(&text[..byte_end], font_size) <= budget {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let byte_end = if lo == char_indices.len() {
            text.len()
        } else {
            char_indices[lo]
        };
        format!("{}{}", &text[..byte_end], ellipsis)
    }

    pub fn is_finite(&self) -> bool {
        const MAX_FONT_METRIC: f32 = 10_000.0;
        self.line_height.is_finite()
            && self.line_height > 0.0
            && self.line_height <= MAX_FONT_METRIC
            && self.char_width.is_finite()
            && self.char_width >= 0.0
            && self.char_width <= MAX_FONT_METRIC
            && self.font_size.is_finite()
            && self.font_size >= 0.0
            && self.font_size <= MAX_FONT_METRIC
    }
}

fn utf16_col_to_byte_offset(s: &str, utf16_col: usize) -> usize {
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        if acc >= utf16_col {
            return idx;
        }
        acc += ch.len_utf16();
    }
    s.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn test_font_metrics_calculations() {
        let metrics = FontMetrics::new("JetBrains Mono", 14.0);
        assert_eq!(metrics.font_size, 14.0);
        assert_eq!(metrics.char_width, 8.0);
        assert_eq!(metrics.line_height, 21.0);
        assert_eq!(metrics.ascent, 11.0);
        assert_eq!(metrics.descent, 10.0);
        assert!(metrics.is_finite());
    }

    #[test]
    fn test_font_metrics_is_finite_validation() {
        let base = FontMetrics::default_monospace();
        assert!(base.is_finite());
        assert!(!(FontMetrics { line_height: 0.0, ..base.clone() }).is_finite());
        assert!(!(FontMetrics { line_height: f32::NAN, ..base.clone() }).is_finite());
        assert!(!(FontMetrics { char_width: -1.0, ..base.clone() }).is_finite());
        assert!(!(FontMetrics { font_size: f32::INFINITY, ..base.clone() }).is_finite());
        assert!(!(FontMetrics { font_size: 20_000.0, ..base }).is_finite());
    }

    #[test]
    fn test_vscode_line_height_rules() {
        // 0 = auto: 1.35x on Windows/Linux, 1.5x on macOS
        assert_eq!(compute_line_height_for_platform(14.0, 0.0, false), 19.0);
        assert_eq!(compute_line_height_for_platform(14.0, 0.0, true), 21.0);
        assert_eq!(compute_line_height_for_platform(20.0, -1.0, false), 27.0);
        // < 8 = multiplier
        assert_eq!(compute_line_height_for_platform(14.0, 1.5, false), 21.0);
        assert_eq!(compute_line_height_for_platform(14.0, 2.0, true), 28.0);
        assert_eq!(compute_line_height_for_platform(14.0, 7.5, false), 105.0);
        // >= 8 = direct pixels
        assert_eq!(compute_line_height_for_platform(14.0, 8.0, false), 8.0);
        assert_eq!(compute_line_height_for_platform(14.0, 24.4, false), 24.0);
    }

    #[test]
    fn test_parse_font_family_list_css_quotes_and_commas() {
        assert_eq!(
            parse_font_family_list("'Fira Code', \"Segoe UI\", 'JetBrains Mono', monospace"),
            vec![
                "Fira Code".to_string(),
                "Segoe UI".to_string(),
                "JetBrains Mono".to_string(),
                "monospace".to_string(),
            ]
        );
        assert_eq!(
            parse_font_family_list(" \"Droid Sans Mono\" , , 'Font, With, Commas', sans-serif "),
            vec![
                "Droid Sans Mono".to_string(),
                "Font, With, Commas".to_string(),
                "sans-serif".to_string(),
            ]
        );
        assert!(parse_font_family_list(" , '' , \"\" ").is_empty());
    }

    #[test]
    fn test_font_weight_ligatures_and_role_defaults() {
        assert_eq!(parse_font_weight_value(&serde_json::json!("normal")), 400);
        assert_eq!(parse_font_weight_value(&serde_json::json!("bold")), 700);
        assert_eq!(parse_font_weight_value(&serde_json::json!("550")), 550);
        assert_eq!(parse_font_weight_value(&serde_json::json!(600)), 600);
        assert_eq!(parse_font_weight_value(&serde_json::json!(1500)), 1000);

        assert_eq!(
            parse_font_ligatures_value(&serde_json::json!(false)),
            FontLigatures::Disabled
        );
        assert_eq!(
            parse_font_ligatures_value(&serde_json::json!(true)),
            FontLigatures::Enabled
        );
        assert_eq!(
            parse_font_ligatures_value(&serde_json::json!("'ss01', 'liga' 0")),
            FontLigatures::Custom("'ss01', 'liga' 0".to_string())
        );
        assert_eq!(
            parse_css_font_features("'ss01', 'liga' 0, 'calt' on"),
            vec![(*b"ss01", 1), (*b"liga", 0), (*b"calt", 1)]
        );

        assert!(default_ui_font_family_for("windows").contains("Segoe UI"));
        assert!(default_ui_font_family_for("macos").contains(".AppleSystemUIFont"));
        assert!(default_ui_font_family_for("linux").contains("Ubuntu"));
        assert!(default_monospace_font_family_for("windows").contains("Consolas"));
        assert!(default_monospace_font_family_for("macos").contains("Menlo"));
        assert!(default_monospace_font_family_for("linux").contains("Droid Sans Mono"));
        assert_eq!(FontMetrics::default_ui().font_size, 13.0);
    }

    #[derive(Debug)]
    struct SpyTextMeasurer {
        width_calls: AtomicUsize,
        prefix_calls: AtomicUsize,
        hit_calls: AtomicUsize,
    }

    impl TextMeasurer for SpyTextMeasurer {
        fn measure_text(&self, text: &str, _font: &FontMetrics, spec: &TextMeasureSpec<'_>) -> f32 {
            self.width_calls.fetch_add(1, Ordering::SeqCst);
            text.chars().count() as f32 * spec.font_size
        }

        fn measure_line_prefix_width(
            &self,
            line: &str,
            byte_end: usize,
            _font: &FontMetrics,
            _tab_size: usize,
        ) -> f32 {
            self.prefix_calls.fetch_add(1, Ordering::SeqCst);
            line[..byte_end.min(line.len())].len() as f32 * 10.0
        }

        fn hit_test_line_utf16(
            &self,
            _line: &str,
            rel_x: f32,
            _font: &FontMetrics,
            _tab_size: usize,
            _round: bool,
        ) -> usize {
            self.hit_calls.fetch_add(1, Ordering::SeqCst);
            (rel_x / 10.0) as usize
        }
    }

    #[test]
    fn test_font_metrics_delegates_to_text_measurer() {
        let spy = Arc::new(SpyTextMeasurer {
            width_calls: AtomicUsize::new(0),
            prefix_calls: AtomicUsize::new(0),
            hit_calls: AtomicUsize::new(0),
        });
        let font = FontMetrics::new("Segoe UI", 13.0)
            .with_measurer(SharedTextMeasurer::from_arc(spy.clone()));
        assert_eq!(font.text_width("abcd"), 52.0);
        assert_eq!(font.line_prefix_width("hello", 3, 4), 30.0);
        assert_eq!(font.hit_test_line_utf16("hello", 25.0, 4, true), 2);
        // nominal_char_width on initial attach + text_width("abcd") => >= 2
        assert!(spy.width_calls.load(Ordering::SeqCst) >= 2);
        assert_eq!(spy.prefix_calls.load(Ordering::SeqCst), 1);
        assert_eq!(spy.hit_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_css_font_family_fallback_chain_resolution() {
        let installed = ["Cascadia Code", "Consolas", "Segoe UI"];
        let lookup = |name: &str| {
            installed
                .iter()
                .find(|fam| fam.eq_ignore_ascii_case(name))
                .map(|s| (*s).to_string())
        };

        // First installed family wins after skipping missing quoted family
        let res = resolve_font_family_chain(
            "'JetBrains Mono', 'Cascadia Code', Consolas, monospace",
            lookup,
        );
        assert_eq!(res, ResolvedFontFamily::Named("Cascadia Code".to_string()));

        // Falls through to Consolas when earlier fonts are missing
        let res2 = resolve_font_family_chain("'NonExistent', \"Missing\", consolas, monospace", lookup);
        assert_eq!(res2, ResolvedFontFamily::Named("Consolas".to_string()));

        // Falls back to explicit generic keyword when none installed
        let res3 = resolve_font_family_chain("'NoFontA', 'NoFontB', ui-sans-serif", lookup);
        assert_eq!(res3, ResolvedFontFamily::Generic(GenericFontFamily::SansSerif));

        // Escaped quotes inside quoted names are stripped cleanly
        assert_eq!(
            parse_font_family_list("'O\\'Reilly Mono',   Cascadia   Code , ui-monospace"),
            vec![
                "O'Reilly Mono".to_string(),
                "Cascadia Code".to_string(),
                "ui-monospace".to_string(),
            ]
        );
    }

    #[test]
    fn test_bidi_pure_hebrew_and_arabic_visual_order_caret_and_hit_test() {
        let font = FontMetrics::new("monospace", 14.0); // char_width = 8.0
        let cw = font.char_width;

        // Pure Hebrew: logical "שלום" (4 chars, 8 bytes) -> visual left-to-right "םולש"
        let hebrew = "שלום";
        let layout = BidiLineLayout::analyze(hebrew, None);
        assert_eq!(layout.base_direction, TextDirection::Rtl);
        assert!(layout.has_rtl);
        assert_eq!(layout.visual_text(hebrew), "םולש");
        assert_eq!(layout.total_visual_cols(), 4);

        // Logical byte 0 (start of RTL) -> rightmost visual col 4
        assert_eq!(layout.logical_to_visual_col(0), 4);
        assert_eq!(layout.logical_to_visual_col(2), 3);
        assert_eq!(layout.logical_to_visual_col(4), 2);
        assert_eq!(layout.logical_to_visual_col(6), 1);
        // Logical byte 8 (end of RTL) -> leftmost visual col 0
        assert_eq!(layout.logical_to_visual_col(8), 0);

        // Caret X coordinates decrease as logical byte advances in RTL
        assert_eq!(font.bidi_caret_x(hebrew, 0, 4), 4.0 * cw);
        assert_eq!(font.bidi_caret_x(hebrew, 2, 4), 3.0 * cw);
        assert_eq!(font.bidi_caret_x(hebrew, 8, 4), 0.0);
        // Full line width remains positive 4 * cw
        assert_eq!(font.line_full_width(hebrew, 4), 4.0 * cw);

        // Hit-testing leftmost pixel hits logical end (after 'ם', byte 8, char 4)
        let left_hit = font.bidi_hit_test(hebrew, 1.0, 4, true);
        assert_eq!(left_hit.byte_offset, 8);
        assert_eq!(left_hit.char_offset, 4);
        assert_eq!(left_hit.utf16_col, 4);
        assert_eq!(left_hit.direction, TextDirection::Rtl);

        // Hit-testing rightmost pixel hits logical start (before 'ש', byte 0, char 0)
        let right_hit = font.bidi_hit_test(hebrew, 3.8 * cw, 4, true);
        assert_eq!(right_hit.byte_offset, 0);
        assert_eq!(right_hit.char_offset, 0);
        assert_eq!(right_hit.utf16_col, 0);

        // Pure Arabic: "مرحبا" (5 chars) -> visual reversed "ابحرم"
        let arabic = "مرحبا";
        let ar_layout = BidiLineLayout::analyze(arabic, None);
        assert_eq!(ar_layout.base_direction, TextDirection::Rtl);
        assert_eq!(ar_layout.visual_text(arabic), "ابحرم");
        assert_eq!(ar_layout.logical_to_visual_col(0), 5);
        assert_eq!(ar_layout.logical_to_visual_col(arabic.len()), 0);
        assert_eq!(font.hit_test_line_utf16(arabic, 0.2 * cw, 4, true), 5);
        assert_eq!(font.hit_test_line_utf16(arabic, 4.8 * cw, 4, true), 0);
    }

    #[test]
    fn test_bidi_mixed_ltr_rtl_and_digits_caret_mapping() {
        let font = FontMetrics::new("monospace", 14.0);
        let cw = font.char_width;

        // Mixed LTR + Hebrew + LTR: base direction LTR
        let mixed = "hi שלום ok";
        let layout = BidiLineLayout::analyze(mixed, None);
        assert_eq!(layout.base_direction, TextDirection::Ltr);
        assert!(layout.has_rtl);
        assert_eq!(layout.visual_runs.len(), 3);
        assert_eq!(layout.visual_text(mixed), "hi םולש ok");

        // LTR prefix "hi " maps 0..3 -> visual cols 0..3
        assert_eq!(layout.logical_to_visual_col(0), 0);
        assert_eq!(layout.logical_to_visual_col(1), 1);
        assert_eq!(layout.logical_to_visual_col(2), 2);
        // Boundary at byte 3: upstream = right of ' ' (3), downstream = right of 'ש' (7)
        assert_eq!(
            layout.logical_to_visual_col_with_affinity(3, CaretAffinity::Upstream),
            3
        );
        assert_eq!(
            layout.logical_to_visual_col_with_affinity(3, CaretAffinity::Downstream),
            7
        );
        // Inside RTL "שלום": after 'ש' (byte 5) -> visual col 6; after 'ל' (byte 7) -> visual col 5
        assert_eq!(layout.logical_to_visual_col(5), 6);
        assert_eq!(layout.logical_to_visual_col(7), 5);
        assert_eq!(layout.logical_to_visual_col(9), 4);
        // LTR suffix " ok" (bytes 11..14) -> visual cols 7..10
        assert_eq!(layout.logical_to_visual_col(11), 7);
        assert_eq!(layout.logical_to_visual_col(12), 8);
        assert_eq!(layout.logical_to_visual_col(14), 10);

        // Click inside 'ש' (visual slot 6..7) on left half -> after 'ש' (byte 5, char 4)
        let hit_sh_left = font.bidi_hit_test(mixed, 6.2 * cw, 4, true);
        assert_eq!(hit_sh_left.byte_offset, 5);
        assert_eq!(hit_sh_left.char_offset, 4);
        // Click inside 'ש' on right half -> before 'ש' (byte 3, char 3)
        let hit_sh_right = font.bidi_hit_test(mixed, 6.8 * cw, 4, true);
        assert_eq!(hit_sh_right.byte_offset, 3);
        assert_eq!(hit_sh_right.char_offset, 3);

        // Mixed Arabic with LTR digits: "عدد 123 نص" (digits stay LTR inside RTL paragraph)
        let ar_digits = "عدد 123 نص";
        let dg_layout = BidiLineLayout::analyze(ar_digits, None);
        assert_eq!(dg_layout.base_direction, TextDirection::Rtl);
        assert!(dg_layout.visual_text(ar_digits).contains("123"));
    }
}
