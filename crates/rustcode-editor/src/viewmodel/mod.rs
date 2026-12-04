//! View Model and line decoration models for rendering.

use crate::cursor::Range;
use crate::view::decorations::{apply_opacity, DecorationTypeOptions, EditorDecorationItem};
use rustcode_platform::render::Rgba;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl DiagnosticSeverity {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Warning => "Warning",
            Self::Information => "Info",
            Self::Hint => "Hint",
        }
    }

    pub fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Error),
            2 => Some(Self::Warning),
            3 => Some(Self::Information),
            4 => Some(Self::Hint),
            _ => None,
        }
    }
}

impl Serialize for DiagnosticSeverity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for DiagnosticSeverity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct DiagnosticSeverityVisitor;

        impl<'de> serde::de::Visitor<'de> for DiagnosticSeverityVisitor {
            type Value = DiagnosticSeverity;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("diagnostic severity integer (1-4) or string")
            }

            fn visit_u64<E>(self, value: u64) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                DiagnosticSeverity::from_u8(value as u8)
                    .ok_or_else(|| E::custom(format!("invalid diagnostic severity integer: {}", value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                self.visit_u64(value as u64)
            }

            fn visit_str<E>(self, value: &str) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                match value.to_lowercase().as_str() {
                    "error" => Ok(DiagnosticSeverity::Error),
                    "warning" => Ok(DiagnosticSeverity::Warning),
                    "information" | "info" => Ok(DiagnosticSeverity::Information),
                    "hint" => Ok(DiagnosticSeverity::Hint),
                    _ => Err(E::custom(format!("unknown diagnostic severity: {}", value))),
                }
            }
        }

        deserializer.deserialize_any(DiagnosticSeverityVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorDiagnostic {
    pub range: Range,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

impl EditorDiagnostic {
    pub fn new(range: Range, severity: DiagnosticSeverity, message: impl Into<String>) -> Self {
        Self {
            range,
            severity,
            message: message.into(),
            source: None,
            code: None,
        }
    }

    pub fn error(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Error, message)
    }

    pub fn warning(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Warning, message)
    }

    pub fn info(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Information, message)
    }

    pub fn hint(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Hint, message)
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn formatted_header(&self) -> String {
        match (&self.source, &self.code) {
            (Some(src), Some(code)) => format!("{} ({})", src, code),
            (Some(src), None) => src.clone(),
            (None, Some(code)) => format!("({})", code),
            (None, None) => self.severity.label().to_string(),
        }
    }

    pub fn to_decoration(&self) -> LineDecoration {
        let kind = match self.severity {
            DiagnosticSeverity::Error => DecorationKind::ErrorSquiggle,
            DiagnosticSeverity::Warning => DecorationKind::WarningSquiggle,
            DiagnosticSeverity::Information => DecorationKind::InfoSquiggle,
            DiagnosticSeverity::Hint => DecorationKind::HintSquiggle,
        };
        LineDecoration {
            range: self.range,
            kind,
            message: Some(self.message.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecorationKind {
    CurrentLine,
    SelectionHighlight,
    WordHighlight,
    ErrorSquiggle,
    WarningSquiggle,
    InfoSquiggle,
    HintSquiggle,
    Breakpoint,
    GitAdded,
    GitModified,
    GitDeleted,
    QuickFix,
    LinkedEditing,
    Custom(String),
}

#[derive(Debug, Clone)]
pub struct LineDecoration {
    pub range: Range,
    pub kind: DecorationKind,
    pub message: Option<String>,
}

/// VS Code-compatible `TextEditorDecorationType` handle pairing a key with render options.
#[derive(Debug, Clone, PartialEq)]
pub struct TextEditorDecorationType {
    pub key: String,
    pub options: DecorationTypeOptions,
}

impl TextEditorDecorationType {
    pub fn new(key: impl Into<String>, options: DecorationTypeOptions) -> Self {
        Self {
            key: key.into(),
            options,
        }
    }

    pub fn from_vscode_json(key: impl Into<String>, value: &serde_json::Value) -> Self {
        Self {
            key: key.into(),
            options: DecorationTypeOptions::from_vscode_json(value),
        }
    }
}

/// Marker projected into the vertical Overview Ruler scrollbar lane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewRulerMarker {
    pub line: usize,
    pub color: Rgba,
    /// Lane bitmask: 1 = Left, 2 = Center, 4 = Right, 7 = Full.
    pub lane: u8,
}

#[derive(Debug, Clone, Default)]
pub struct DecorationModel {
    decorations: Vec<LineDecoration>,
    types: BTreeMap<String, TextEditorDecorationType>,
    typed_decorations: BTreeMap<String, Vec<EditorDecorationItem>>,
}

impl DecorationModel {
    pub fn new() -> Self {
        Self {
            decorations: Vec::new(),
            types: BTreeMap::new(),
            typed_decorations: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, decoration: LineDecoration) {
        self.decorations.push(decoration);
    }

    pub fn clear(&mut self) {
        self.decorations.clear();
    }

    pub fn clear_all(&mut self) {
        self.decorations.clear();
        self.typed_decorations.clear();
    }

    pub fn len(&self) -> usize {
        self.decorations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.decorations.is_empty() && self.typed_decorations.is_empty()
    }

    pub fn all(&self) -> &[LineDecoration] {
        &self.decorations
    }

    pub fn for_line(&self, line: usize) -> Vec<&LineDecoration> {
        self.decorations
            .iter()
            .filter(|d| d.range.start.line <= line && d.range.end.line >= line)
            .collect()
    }

    pub fn register_type(&mut self, decoration_type: TextEditorDecorationType) {
        self.types
            .insert(decoration_type.key.clone(), decoration_type);
    }

    pub fn register_type_options(
        &mut self,
        key: impl Into<String>,
        options: DecorationTypeOptions,
    ) {
        let key = key.into();
        self.types
            .insert(key.clone(), TextEditorDecorationType { key, options });
    }

    pub fn remove_type(&mut self, key: &str) {
        self.types.remove(key);
        self.typed_decorations.remove(key);
    }

    pub fn decoration_type(&self, key: &str) -> Option<&TextEditorDecorationType> {
        self.types.get(key)
    }

    pub fn decoration_types(&self) -> &BTreeMap<String, TextEditorDecorationType> {
        &self.types
    }

    pub fn set_type_decorations(
        &mut self,
        key: impl Into<String>,
        items: Vec<EditorDecorationItem>,
    ) {
        let key = key.into();
        if items.is_empty() {
            self.typed_decorations.remove(&key);
        } else {
            self.typed_decorations.insert(key, items);
        }
    }

    pub fn type_decorations(&self, key: &str) -> &[EditorDecorationItem] {
        self.typed_decorations
            .get(key)
            .map_or(&[], Vec::as_slice)
    }

    pub fn all_typed_decorations(&self) -> &BTreeMap<String, Vec<EditorDecorationItem>> {
        &self.typed_decorations
    }

    pub fn clear_typed_decorations(&mut self) {
        self.typed_decorations.clear();
    }

    pub fn typed_decoration_count(&self) -> usize {
        self.typed_decorations.values().map(Vec::len).sum()
    }

    pub fn has_typed_decorations(&self) -> bool {
        !self.typed_decorations.is_empty()
    }

    /// Return resolved `(item, effective_options)` pairs intersecting `line`.
    pub fn typed_for_line(&self, line: usize) -> Vec<(&EditorDecorationItem, DecorationTypeOptions)> {
        let mut out = Vec::new();
        for (dec_key, items) in &self.typed_decorations {
            let base_opts = self
                .types
                .get(dec_key)
                .map(|t| t.options.clone())
                .unwrap_or_default();
            for item in items {
                if line < item.range.start.line || line > item.range.end.line {
                    continue;
                }
                let eff = match &item.render_options_override {
                    Some(ovr) => base_opts.merge_override(ovr),
                    None => base_opts.clone(),
                };
                out.push((item, eff));
            }
        }
        out
    }

    /// Collect Overview Ruler markers defined by registered `TextEditorDecorationType` items.
    pub fn overview_ruler_markers(&self) -> Vec<OverviewRulerMarker> {
        let mut out = Vec::new();
        for (dec_key, items) in &self.typed_decorations {
            let base_opts = self.types.get(dec_key).map(|t| &t.options);
            for item in items {
                let ruler_color = item
                    .render_options_override
                    .as_ref()
                    .and_then(|o| o.overview_ruler_color)
                    .or_else(|| base_opts.and_then(|b| b.overview_ruler_color));
                let Some(color) = ruler_color else {
                    continue;
                };
                let lane = item
                    .render_options_override
                    .as_ref()
                    .and_then(|o| o.overview_ruler_lane)
                    .or_else(|| base_opts.and_then(|b| b.overview_ruler_lane))
                    .unwrap_or(7);
                let opacity = item
                    .render_options_override
                    .as_ref()
                    .and_then(|o| o.opacity)
                    .or_else(|| base_opts.and_then(|b| b.opacity));
                out.push(OverviewRulerMarker {
                    line: item.range.start.line,
                    color: apply_opacity(color, opacity),
                    lane,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::Position;

    #[test]
    fn test_decoration_model_types_and_overview_ruler_markers() {
        let mut model = DecorationModel::new();
        assert!(model.is_empty());
        assert!(!model.has_typed_decorations());

        let dec_type = TextEditorDecorationType::from_vscode_json(
            "highlight-key",
            &serde_json::json!({
                "backgroundColor": "#33669980",
                "overviewRulerColor": "#ff5500",
                "overviewRulerLane": 4,
                "isWholeLine": true
            }),
        );
        model.register_type(dec_type);
        model.set_type_decorations(
            "highlight-key",
            vec![EditorDecorationItem {
                range: Range::new(Position::new(2, 0), Position::new(2, 5)),
                hover_message: Some("note".to_string()),
                render_options_override: None,
            }],
        );
        assert!(model.has_typed_decorations());
        assert_eq!(model.typed_for_line(2).len(), 1);
        assert!(model.typed_for_line(0).is_empty());

        let markers = model.overview_ruler_markers();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].line, 2);
        assert_eq!(markers[0].lane, 4);

        model.add(LineDecoration {
            range: Range::new(Position::new(1, 0), Position::new(1, 4)),
            kind: DecorationKind::GitModified,
            message: None,
        });
        assert_eq!(model.for_line(1).len(), 1);
        model.remove_type("highlight-key");
        assert!(!model.has_typed_decorations());
    }
}
