//! Font metrics, role resolution, CSS font-family parsing, and text measurement traits.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, OnceLock};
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

/// Parse a comma-separated CSS-style `font-family` list, allowing `'...'` or `"..."` quotes.
pub fn parse_font_family_list(spec: &str) -> Vec<String> {
    let mut families = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;

    for ch in spec.chars() {
        match in_quote {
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
    let unquoted = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    };
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_string())
    }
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
        "windows" => "\"Segoe UI\", sans-serif",
        "macos" => "\".AppleSystemUIFont\", \"SF Pro Text\", sans-serif",
        _ => "\"Ubuntu\", sans-serif",
    }
}

/// Default monospace editor/terminal font-family list for the given OS name.
pub fn default_monospace_font_family_for(os: &str) -> &'static str {
    match os {
        "windows" => "Consolas, monospace",
        "macos" => "Menlo, monospace",
        _ => "\"Droid Sans Mono\", monospace",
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
    /// wide/CJK/emoji glyphs, kerning, and ligatures.
    fn measure_line_prefix_width(
        &self,
        line: &str,
        byte_end: usize,
        font: &FontMetrics,
        tab_size: usize,
    ) -> f32;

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
        headless_prefix_display_cols(&line[..clamped], tab_size) as f32 * font.char_width
    }

    fn hit_test_line_utf16(
        &self,
        line: &str,
        rel_x: f32,
        font: &FontMetrics,
        tab_size: usize,
        round: bool,
    ) -> usize {
        if !rel_x.is_finite()
            || rel_x <= 0.0
            || !font.char_width.is_finite()
            || font.char_width <= 0.0
        {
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
        self.line_prefix_width(line, line.len(), tab_size)
    }

    /// Hit-test horizontal pixel offset `rel_x` on `line`, returning the UTF-16 column.
    pub fn hit_test_line_utf16(
        &self,
        line: &str,
        rel_x: f32,
        tab_size: usize,
        round: bool,
    ) -> usize {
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
}
