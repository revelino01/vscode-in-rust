//! VS Code-compatible editor decoration types, option parsers, and comment threads.

use crate::cursor::{Position, Range};
use rustcode_platform::render::{Hsla, Rgba};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecorationAttachmentStyle {
    pub content_text: Option<String>,
    pub color: Option<Rgba>,
    pub background_color: Option<Rgba>,
    pub margin: Option<String>,
    pub font_style: Option<String>,
    pub font_weight: Option<String>,
}

impl DecorationAttachmentStyle {
    fn from_vscode_json(val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        let style = Self {
            content_text: obj
                .get("contentText")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            color: obj.get("color").and_then(parse_vscode_color_value),
            background_color: obj.get("backgroundColor").and_then(parse_vscode_color_value),
            margin: obj
                .get("margin")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            font_style: obj
                .get("fontStyle")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            font_weight: obj
                .get("fontWeight")
                .and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                }),
        };
        if style == Self::default() {
            None
        } else {
            Some(style)
        }
    }

    fn fill_missing_from(&mut self, fallback: &Self) {
        if self.content_text.is_none() {
            self.content_text = fallback.content_text.clone();
        }
        if self.color.is_none() {
            self.color = fallback.color;
        }
        if self.background_color.is_none() {
            self.background_color = fallback.background_color;
        }
        if self.margin.is_none() {
            self.margin = fallback.margin.clone();
        }
        if self.font_style.is_none() {
            self.font_style = fallback.font_style.clone();
        }
        if self.font_weight.is_none() {
            self.font_weight = fallback.font_weight.clone();
        }
    }

    fn merge_override(&self, ovr: &Self) -> Self {
        Self {
            content_text: ovr
                .content_text
                .clone()
                .or_else(|| self.content_text.clone()),
            color: ovr.color.or(self.color),
            background_color: ovr.background_color.or(self.background_color),
            margin: ovr.margin.clone().or_else(|| self.margin.clone()),
            font_style: ovr.font_style.clone().or_else(|| self.font_style.clone()),
            font_weight: ovr.font_weight.clone().or_else(|| self.font_weight.clone()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecorationTypeOptions {
    pub background_color: Option<Rgba>,
    pub color: Option<Rgba>,
    pub border_color: Option<Rgba>,
    pub border_width: f32,
    pub is_whole_line: bool,
    pub overview_ruler_color: Option<Rgba>,
    pub overview_ruler_lane: Option<u8>,
    pub before: Option<DecorationAttachmentStyle>,
    pub after: Option<DecorationAttachmentStyle>,
    pub opacity: Option<f32>,
    pub text_decoration: Option<String>,
}

impl DecorationTypeOptions {
    /// Parse VS Code `DecorationRenderOptions` JSON into `DecorationTypeOptions`.
    ///
    /// Supports top-level properties with `dark` and `light` fallback blocks,
    /// `#rgb`/`#rgba`/`#rrggbb`/`#rrggbbaa`/`rgb(...)`/`rgba(...)`/`hsl(...)`/`hsla(...)`/named CSS colors,
    /// `ThemeColor` objects for common diagnostic colors, and CSS `border` shorthand parsing.
    pub fn from_vscode_json(val: &Value) -> Self {
        let Some(obj) = val.as_object() else {
            return Self::default();
        };

        let mut opts = Self::parse_single_block(obj);

        // Apply `dark` then `light` as fallback blocks for fields not set at top-level.
        for theme_key in ["dark", "light"] {
            if let Some(sub_obj) = obj.get(theme_key).and_then(Value::as_object) {
                let fallback = Self::parse_single_block(sub_obj);
                opts.fill_missing_from(&fallback);
            }
        }

        opts
    }

    fn parse_single_block(obj: &serde_json::Map<String, Value>) -> Self {
        let mut opts = Self::default();

        if let Some(bg) = obj.get("backgroundColor").and_then(parse_vscode_color_value) {
            opts.background_color = Some(bg);
        }
        if let Some(fg) = obj.get("color").and_then(parse_vscode_color_value) {
            opts.color = Some(fg);
        }

        // Parse CSS `border` shorthand first (e.g. "1px solid #ff0000"), then allow explicit
        // `borderColor` / `borderWidth` properties to override.
        if let Some(border_str) = obj.get("border").and_then(Value::as_str) {
            let (bw, bc) = parse_css_border_shorthand(border_str);
            if let Some(w) = bw {
                opts.border_width = w;
            }
            if let Some(c) = bc {
                opts.border_color = Some(c);
            }
        }
        if let Some(bc) = obj.get("borderColor").and_then(parse_vscode_color_value) {
            opts.border_color = Some(bc);
        }
        if let Some(bw) = obj.get("borderWidth").and_then(parse_css_length_value) {
            opts.border_width = bw;
        }

        if let Some(whole) = obj.get("isWholeLine").and_then(Value::as_bool) {
            opts.is_whole_line = whole;
        }
        if let Some(orc) = obj
            .get("overviewRulerColor")
            .and_then(parse_vscode_color_value)
        {
            opts.overview_ruler_color = Some(orc);
        }
        if let Some(lane) = obj
            .get("overviewRulerLane")
            .and_then(parse_overview_ruler_lane)
        {
            opts.overview_ruler_lane = Some(lane);
        }

        if let Some(before) = obj
            .get("before")
            .and_then(DecorationAttachmentStyle::from_vscode_json)
        {
            opts.before = Some(before);
        }
        if let Some(after) = obj
            .get("after")
            .and_then(DecorationAttachmentStyle::from_vscode_json)
        {
            opts.after = Some(after);
        }

        if let Some(op) = obj.get("opacity").and_then(parse_opacity_value) {
            opts.opacity = Some(op);
        }
        if let Some(td) = obj.get("textDecoration").and_then(Value::as_str) {
            let trimmed = td.trim();
            if !trimmed.is_empty() {
                opts.text_decoration = Some(trimmed.to_string());
            }
        }

        opts
    }

    fn fill_missing_from(&mut self, fallback: &Self) {
        if self.background_color.is_none() {
            self.background_color = fallback.background_color;
        }
        if self.color.is_none() {
            self.color = fallback.color;
        }
        if self.border_color.is_none() {
            self.border_color = fallback.border_color;
        }
        if self.border_width <= 0.0 && fallback.border_width > 0.0 {
            self.border_width = fallback.border_width;
        }
        if !self.is_whole_line && fallback.is_whole_line {
            self.is_whole_line = true;
        }
        if self.overview_ruler_color.is_none() {
            self.overview_ruler_color = fallback.overview_ruler_color;
        }
        if self.overview_ruler_lane.is_none() {
            self.overview_ruler_lane = fallback.overview_ruler_lane;
        }
        match (&mut self.before, &fallback.before) {
            (Some(cur), Some(fb)) => cur.fill_missing_from(fb),
            (None, Some(fb)) => self.before = Some(fb.clone()),
            _ => {}
        }
        match (&mut self.after, &fallback.after) {
            (Some(cur), Some(fb)) => cur.fill_missing_from(fb),
            (None, Some(fb)) => self.after = Some(fb.clone()),
            _ => {}
        }
        if self.opacity.is_none() {
            self.opacity = fallback.opacity;
        }
        if self.text_decoration.is_none() {
            self.text_decoration = fallback.text_decoration.clone();
        }
    }

    pub(crate) fn merge_override(&self, ovr: &Self) -> Self {
        let before = match (&self.before, &ovr.before) {
            (Some(base), Some(o)) => Some(base.merge_override(o)),
            (None, Some(o)) => Some(o.clone()),
            (Some(base), None) => Some(base.clone()),
            (None, None) => None,
        };
        let after = match (&self.after, &ovr.after) {
            (Some(base), Some(o)) => Some(base.merge_override(o)),
            (None, Some(o)) => Some(o.clone()),
            (Some(base), None) => Some(base.clone()),
            (None, None) => None,
        };
        Self {
            background_color: ovr.background_color.or(self.background_color),
            color: ovr.color.or(self.color),
            border_color: ovr.border_color.or(self.border_color),
            border_width: if ovr.border_width > 0.0 {
                ovr.border_width
            } else {
                self.border_width
            },
            is_whole_line: self.is_whole_line || ovr.is_whole_line,
            overview_ruler_color: ovr.overview_ruler_color.or(self.overview_ruler_color),
            overview_ruler_lane: ovr.overview_ruler_lane.or(self.overview_ruler_lane),
            before,
            after,
            opacity: ovr.opacity.or(self.opacity),
            text_decoration: ovr
                .text_decoration
                .clone()
                .or_else(|| self.text_decoration.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditorDecorationItem {
    pub range: Range,
    pub hover_message: Option<String>,
    pub render_options_override: Option<DecorationTypeOptions>,
}

impl EditorDecorationItem {
    /// Parse an array of VS Code `Range` or `DecorationOptions` JSON values.
    pub fn parse_vscode_ranges_or_options(items: &[Value]) -> Vec<Self> {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            if let Some(parsed) = parse_single_decoration_item(item) {
                out.push(parsed);
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCommentThread {
    pub id: String,
    pub controller_id: String,
    pub line: usize,
    pub label: Option<String>,
    pub author: String,
    pub body: String,
    pub comment_count: usize,
    pub collapsed: bool,
}

fn parse_single_decoration_item(val: &Value) -> Option<EditorDecorationItem> {
    if let Some(obj) = val.as_object() {
        // DecorationOptions: { range, hoverMessage?, renderOptions? }
        if let Some(range_val) = obj.get("range") {
            let range = parse_vscode_range(range_val)?;
            let hover_message = obj.get("hoverMessage").and_then(parse_hover_message);
            let render_options_override = obj
                .get("renderOptions")
                .filter(|v| v.is_object())
                .map(DecorationTypeOptions::from_vscode_json);
            return Some(EditorDecorationItem {
                range,
                hover_message,
                render_options_override,
            });
        }
    }

    // Bare Range object / tuple
    let range = parse_vscode_range(val)?;
    Some(EditorDecorationItem {
        range,
        hover_message: None,
        render_options_override: None,
    })
}

fn parse_vscode_position(val: &Value) -> Option<Position> {
    let obj = val.as_object()?;
    let line = obj.get("line").and_then(Value::as_u64)? as usize;
    let col = obj
        .get("character")
        .or_else(|| obj.get("column"))
        .and_then(Value::as_u64)? as usize;
    Some(Position::new(line, col))
}

fn parse_vscode_range(val: &Value) -> Option<Range> {
    if let Some(obj) = val.as_object() {
        if let (Some(s), Some(e)) = (
            obj.get("start").and_then(parse_vscode_position),
            obj.get("end").and_then(parse_vscode_position),
        ) {
            return Some(if s <= e {
                Range::new(s, e)
            } else {
                Range::new(e, s)
            });
        }
        // Fallback for 1-based Monaco-style Range objects
        if let (Some(sl), Some(sc), Some(el), Some(ec)) = (
            obj.get("startLineNumber").and_then(Value::as_u64),
            obj.get("startColumn").and_then(Value::as_u64),
            obj.get("endLineNumber").and_then(Value::as_u64),
            obj.get("endColumn").and_then(Value::as_u64),
        ) {
            let s = Position::new(
                sl.saturating_sub(1) as usize,
                sc.saturating_sub(1) as usize,
            );
            let e = Position::new(
                el.saturating_sub(1) as usize,
                ec.saturating_sub(1) as usize,
            );
            return Some(if s <= e {
                Range::new(s, e)
            } else {
                Range::new(e, s)
            });
        }
    } else if let Some(arr) = val.as_array() {
        if arr.len() == 2 {
            if let (Some(s), Some(e)) = (
                parse_vscode_position(&arr[0]),
                parse_vscode_position(&arr[1]),
            ) {
                return Some(if s <= e {
                    Range::new(s, e)
                } else {
                    Range::new(e, s)
                });
            }
        } else if arr.len() == 4 {
            if let (Some(sl), Some(sc), Some(el), Some(ec)) = (
                arr[0].as_u64(),
                arr[1].as_u64(),
                arr[2].as_u64(),
                arr[3].as_u64(),
            ) {
                let s = Position::new(sl as usize, sc as usize);
                let e = Position::new(el as usize, ec as usize);
                return Some(if s <= e {
                    Range::new(s, e)
                } else {
                    Range::new(e, s)
                });
            }
        }
    }
    None
}

fn parse_hover_message(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => (!s.is_empty()).then(|| s.clone()),
        Value::Object(obj) => obj
            .get("value")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(parse_hover_message).collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n\n"))
            }
        }
        _ => None,
    }
}

fn parse_overview_ruler_lane(val: &Value) -> Option<u8> {
    match val {
        Value::Number(n) => n.as_u64().and_then(|v| u8::try_from(v).ok()),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "left" => Some(1),
            "center" => Some(2),
            "right" => Some(4),
            "full" => Some(7),
            other => other.parse::<u8>().ok(),
        },
        _ => None,
    }
}

fn parse_opacity_value(val: &Value) -> Option<f32> {
    let raw = match val {
        Value::Number(n) => n.as_f64()? as f32,
        Value::String(s) => s.trim().parse::<f32>().ok()?,
        _ => return None,
    };
    if raw.is_finite() {
        Some(raw.clamp(0.0, 1.0))
    } else {
        None
    }
}

fn parse_css_length_value(val: &Value) -> Option<f32> {
    match val {
        Value::Number(n) => {
            let f = n.as_f64()? as f32;
            (f.is_finite() && f >= 0.0).then_some(f)
        }
        Value::String(s) => parse_css_length_str(s),
        _ => None,
    }
}

fn parse_css_length_str(s: &str) -> Option<f32> {
    let lower = s.trim().to_ascii_lowercase();
    match lower.as_str() {
        "thin" => return Some(1.0),
        "medium" => return Some(2.0),
        "thick" => return Some(3.0),
        _ => {}
    }
    let (num_str, scale) = if let Some(n) = lower.strip_suffix("px") {
        (n, 1.0_f32)
    } else if let Some(n) = lower.strip_suffix("pt") {
        (n, 1.333_f32)
    } else if let Some(n) = lower.strip_suffix("rem") {
        (n, 14.0_f32)
    } else if let Some(n) = lower.strip_suffix("em") {
        (n, 14.0_f32)
    } else if let Some(n) = lower.strip_suffix("ch") {
        (n, 8.0_f32)
    } else {
        (lower.as_str(), 1.0_f32)
    };
    let parsed = num_str.trim().parse::<f32>().ok()?;
    (parsed.is_finite() && parsed >= 0.0).then_some(parsed * scale)
}

fn split_css_tokens(s: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = s.as_bytes();
    let mut start: Option<usize> = None;
    let mut paren_depth: usize = 0;

    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => {
                if start.is_none() {
                    start = Some(i);
                }
                paren_depth += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            b' ' | b'\t' | b'\r' | b'\n' if paren_depth == 0 => {
                if let Some(st) = start.take() {
                    tokens.push(&s[st..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(st) = start {
        tokens.push(&s[st..]);
    }
    tokens
}

fn parse_css_border_shorthand(s: &str) -> (Option<f32>, Option<Rgba>) {
    let mut width = None;
    let mut color = None;
    for tok in split_css_tokens(s) {
        let lower = tok.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "solid"
                | "dashed"
                | "dotted"
                | "double"
                | "groove"
                | "ridge"
                | "inset"
                | "outset"
                | "none"
                | "hidden"
        ) {
            continue;
        }
        if color.is_none() {
            if let Some(c) = parse_css_color(tok) {
                color = Some(c);
                continue;
            }
        }
        if width.is_none() {
            if let Some(w) = parse_css_length_str(tok) {
                width = Some(w);
            }
        }
    }
    (width, color)
}

fn parse_vscode_color_value(val: &Value) -> Option<Rgba> {
    match val {
        Value::String(s) => parse_css_color(s),
        Value::Object(obj) => {
            let id = obj.get("id").and_then(Value::as_str)?;
            theme_color_fallback(id)
        }
        _ => None,
    }
}

fn theme_color_fallback(id: &str) -> Option<Rgba> {
    match id {
        "editorError.foreground" | "editorOverviewRuler.errorForeground" | "errorForeground" => {
            Rgba::from_hex("#f14c4c")
        }
        "editorError.background" => Rgba::from_hex("#f14c4c26"),
        "editorWarning.foreground" | "editorOverviewRuler.warningForeground" => {
            Rgba::from_hex("#cca700")
        }
        "editorWarning.background" => Rgba::from_hex("#cca70026"),
        "editorInfo.foreground" | "editorOverviewRuler.infoForeground" => {
            Rgba::from_hex("#3794ff")
        }
        "editorInfo.background" => Rgba::from_hex("#3794ff26"),
        "editorHint.foreground" => Rgba::from_hex("#eeeeee99"),
        "gitDecoration.addedResourceForeground" | "editorGutter.addedBackground" => {
            Rgba::from_hex("#81b88b")
        }
        "gitDecoration.modifiedResourceForeground" | "editorGutter.modifiedBackground" => {
            Rgba::from_hex("#e2c08d")
        }
        "gitDecoration.deletedResourceForeground" | "editorGutter.deletedBackground" => {
            Rgba::from_hex("#c74e39")
        }
        _ => None,
    }
}

/// Parse a CSS color string (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`, `rgba(...)`,
/// `hsl(...)`, `hsla(...)`, `transparent`, and common CSS named colors).
pub(crate) fn parse_css_color(raw: &str) -> Option<Rgba> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with('#') {
        return Rgba::from_hex(s);
    }

    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Rgba::transparent());
    }

    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return parse_rgb_function(inner);
    }

    if let Some(inner) = lower
        .strip_prefix("hsla(")
        .or_else(|| lower.strip_prefix("hsl("))
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return parse_hsl_function(inner);
    }

    parse_named_css_color(&lower)
}

fn parse_rgb_function(inner: &str) -> Option<Rgba> {
    let normalized = inner.replace('/', " ");
    let parts: Vec<&str> = if normalized.contains(',') {
        normalized
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    } else {
        normalized.split_whitespace().collect()
    };
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }

    let parse_channel = |tok: &str| -> Option<f32> {
        if let Some(pct) = tok.strip_suffix('%') {
            let v = pct.trim().parse::<f32>().ok()?;
            v.is_finite().then_some((v / 100.0).clamp(0.0, 1.0))
        } else {
            let v = tok.parse::<f32>().ok()?;
            v.is_finite().then_some((v / 255.0).clamp(0.0, 1.0))
        }
    };

    let parse_alpha = |tok: &str| -> Option<f32> {
        if let Some(pct) = tok.strip_suffix('%') {
            let v = pct.trim().parse::<f32>().ok()?;
            v.is_finite().then_some((v / 100.0).clamp(0.0, 1.0))
        } else {
            let v = tok.parse::<f32>().ok()?;
            v.is_finite().then_some(v.clamp(0.0, 1.0))
        }
    };

    let r = parse_channel(parts[0])?;
    let g = parse_channel(parts[1])?;
    let b = parse_channel(parts[2])?;
    let a = if parts.len() == 4 {
        parse_alpha(parts[3])?
    } else {
        1.0
    };
    Some(Rgba::new(r, g, b, a))
}

fn parse_hsl_function(inner: &str) -> Option<Rgba> {
    let normalized = inner.replace('/', " ");
    let parts: Vec<&str> = if normalized.contains(',') {
        normalized
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    } else {
        normalized.split_whitespace().collect()
    };
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }

    let h = parts[0].trim_end_matches("deg").parse::<f32>().ok()?;
    let s = parts[1].strip_suffix('%')?.trim().parse::<f32>().ok()? / 100.0;
    let l = parts[2].strip_suffix('%')?.trim().parse::<f32>().ok()? / 100.0;
    let a = if parts.len() == 4 {
        if let Some(pct) = parts[3].strip_suffix('%') {
            pct.trim().parse::<f32>().ok()? / 100.0
        } else {
            parts[3].parse::<f32>().ok()?
        }
    } else {
        1.0
    };
    if !h.is_finite() || !s.is_finite() || !l.is_finite() || !a.is_finite() {
        return None;
    }
    Some(Hsla::new(h, s, l, a).to_rgba())
}

fn parse_named_css_color(name: &str) -> Option<Rgba> {
    let hex = match name {
        "black" => "#000000",
        "white" => "#ffffff",
        "red" => "#ff0000",
        "green" => "#008000",
        "blue" => "#0000ff",
        "yellow" => "#ffff00",
        "cyan" | "aqua" => "#00ffff",
        "magenta" | "fuchsia" => "#ff00ff",
        "gray" | "grey" => "#808080",
        "darkgray" | "darkgrey" => "#a9a9a9",
        "lightgray" | "lightgrey" => "#d3d3d3",
        "dimgray" | "dimgrey" => "#696969",
        "silver" => "#c0c0c0",
        "maroon" => "#800000",
        "olive" => "#808000",
        "lime" => "#00ff00",
        "teal" => "#008080",
        "navy" => "#000080",
        "purple" => "#800080",
        "orange" => "#ffa500",
        "orangered" => "#ff4500",
        "darkorange" => "#ff8c00",
        "gold" => "#ffd700",
        "goldenrod" => "#daa520",
        "pink" => "#ffc0cb",
        "hotpink" => "#ff69b4",
        "deeppink" => "#ff1493",
        "brown" => "#a52a2a",
        "coral" => "#ff7f50",
        "crimson" => "#dc143c",
        "darkred" => "#8b0000",
        "darkgreen" => "#006400",
        "darkblue" => "#00008b",
        "darkcyan" => "#008b8b",
        "darkmagenta" => "#8b008b",
        "darkviolet" => "#9400d3",
        "indigo" => "#4b0082",
        "violet" => "#ee82ee",
        "plum" => "#dda0dd",
        "salmon" => "#fa8072",
        "tomato" => "#ff6347",
        "khaki" => "#f0e68c",
        "beige" => "#f5f5dc",
        "ivory" => "#fffff0",
        "tan" => "#d2b48c",
        "chocolate" => "#d2691e",
        "peru" => "#cd853f",
        "sienna" => "#a0522d",
        "turquoise" => "#40e0d0",
        "skyblue" => "#87ceeb",
        "deepskyblue" => "#00bfff",
        "dodgerblue" => "#1e90ff",
        "steelblue" => "#4682b4",
        "royalblue" => "#4169e1",
        "cornflowerblue" => "#6495ed",
        "slateblue" => "#6a5acd",
        "mediumseagreen" => "#3cb371",
        "seagreen" => "#2e8b57",
        "forestgreen" => "#228b22",
        "limegreen" => "#32cd32",
        "yellowgreen" => "#9acd32",
        "chartreuse" => "#7fff00",
        "springgreen" => "#00ff7f",
        "aquamarine" => "#7fffd4",
        "midnightblue" => "#191970",
        "slategray" | "slategrey" => "#708090",
        "whitesmoke" => "#f5f5f5",
        "snow" => "#fffafa",
        "ghostwhite" => "#f8f8ff",
        "aliceblue" => "#f0f8ff",
        "azure" => "#f0ffff",
        "lavender" => "#e6e6fa",
        "rebeccapurple" => "#663399",
        "indianred" => "#cd5c5c",
        "firebrick" => "#b22222",
        "lightgreen" => "#90ee90",
        "lightblue" => "#add8e6",
        "lightyellow" => "#ffffe0",
        "lightcoral" => "#f08080",
        "lightcyan" => "#e0ffff",
        "lightpink" => "#ffb6c1",
        _ => return None,
    };
    Rgba::from_hex(hex)
}

pub(crate) fn apply_opacity(color: Rgba, opacity: Option<f32>) -> Rgba {
    match opacity {
        Some(op) if op.is_finite() => Rgba::new(color.r, color.g, color.b, color.a * op.clamp(0.0, 1.0)),
        _ => color,
    }
}

pub(crate) fn is_bold_font_weight(weight: &str) -> bool {
    let lower = weight.trim().to_ascii_lowercase();
    if lower == "bold" || lower == "bolder" {
        return true;
    }
    lower.parse::<u16>().is_ok_and(|w| w >= 600)
}

pub(crate) fn parse_css_margin_left_px(margin: &str, font_size: f32) -> f32 {
    let tokens: Vec<&str> = margin.split_whitespace().collect();
    let left_tok = match tokens.len() {
        1 => tokens[0],
        2 | 3 => tokens[1],
        n if n >= 4 => tokens[3],
        _ => return 0.0,
    };
    let lower = left_tok.trim().to_ascii_lowercase();
    let px = if let Some(n) = lower.strip_suffix("px") {
        n.trim().parse::<f32>().unwrap_or(0.0)
    } else if let Some(n) = lower.strip_suffix("em") {
        n.trim().parse::<f32>().unwrap_or(0.0) * font_size.max(8.0)
    } else if let Some(n) = lower.strip_suffix("ch") {
        n.trim().parse::<f32>().unwrap_or(0.0) * (font_size.max(8.0) * 0.6)
    } else {
        lower.parse::<f32>().unwrap_or(0.0)
    };
    if px.is_finite() {
        px.clamp(0.0, 120.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_decoration_type_options_from_vscode_json_and_fallbacks() {
        let val = json!({
            "backgroundColor": "rgba(255, 0, 0, 0.25)",
            "border": "2px solid #00ff00",
            "isWholeLine": true,
            "overviewRulerColor": "crimson",
            "overviewRulerLane": 4,
            "opacity": "0.8",
            "textDecoration": "underline",
            "after": {
                "contentText": "Base Msg",
                "margin": "0 0 0 1em",
                "fontStyle": "italic",
                "fontWeight": "bold"
            },
            "dark": {
                "color": "#abc",
                "after": {
                    "color": "rgb(10, 20, 30)"
                }
            },
            "light": {
                "color": "#111111",
                "before": {
                    "contentText": ">>",
                    "backgroundColor": "#11223380"
                }
            }
        });

        let opts = DecorationTypeOptions::from_vscode_json(&val);
        assert_eq!(opts.background_color, Some(Rgba::new(1.0, 0.0, 0.0, 0.25)));
        // `dark` fills top-level missing `color` (#abc = #aabbcc), winning over `light`
        assert_eq!(opts.color, Rgba::from_hex("#aabbcc"));
        assert_eq!(opts.border_color, Rgba::from_hex("#00ff00"));
        assert!((opts.border_width - 2.0).abs() < 1e-4);
        assert!(opts.is_whole_line);
        assert_eq!(opts.overview_ruler_color, Rgba::from_hex("#dc143c"));
        assert_eq!(opts.overview_ruler_lane, Some(4));
        assert!((opts.opacity.unwrap() - 0.8).abs() < 1e-4);
        assert_eq!(opts.text_decoration.as_deref(), Some("underline"));

        // `after` combines top-level contentText with `dark.after.color`
        let after = opts.after.as_ref().unwrap();
        assert_eq!(after.content_text.as_deref(), Some("Base Msg"));
        assert_eq!(
            after.color,
            Some(Rgba::new(10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0))
        );
        assert_eq!(after.font_style.as_deref(), Some("italic"));
        assert_eq!(after.font_weight.as_deref(), Some("bold"));

        // `light.before` used as fallback when absent in top-level and `dark`
        let before = opts.before.as_ref().unwrap();
        assert_eq!(before.content_text.as_deref(), Some(">>"));
        assert_eq!(before.background_color, Rgba::from_hex("#11223380"));
    }

    #[test]
    fn test_parse_vscode_ranges_or_options() {
        let items = vec![
            json!({
                "start": { "line": 1, "character": 2 },
                "end": { "line": 1, "character": 9 }
            }),
            json!({
                "range": {
                    "start": { "line": 3, "character": 0 },
                    "end": { "line": 3, "character": 12 }
                },
                "hoverMessage": { "value": "Type mismatch" },
                "renderOptions": {
                    "after": {
                        "contentText": "expected i32",
                        "color": "#ff5555"
                    }
                }
            }),
        ];

        let parsed = EditorDecorationItem::parse_vscode_ranges_or_options(&items);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0].range,
            Range::new(Position::new(1, 2), Position::new(1, 9))
        );
        assert!(parsed[0].hover_message.is_none());
        assert!(parsed[0].render_options_override.is_none());

        assert_eq!(
            parsed[1].range,
            Range::new(Position::new(3, 0), Position::new(3, 12))
        );
        assert_eq!(parsed[1].hover_message.as_deref(), Some("Type mismatch"));
        let ovr = parsed[1].render_options_override.as_ref().unwrap();
        assert_eq!(
            ovr.after.as_ref().unwrap().content_text.as_deref(),
            Some("expected i32")
        );
        assert_eq!(ovr.after.as_ref().unwrap().color, Rgba::from_hex("#ff5555"));
    }
}
