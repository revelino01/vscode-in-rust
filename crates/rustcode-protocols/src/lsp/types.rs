use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum DiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl<'de> Deserialize<'de> for DiagnosticSeverity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SeverityVisitor;
        impl<'de> serde::de::Visitor<'de> for SeverityVisitor {
            type Value = DiagnosticSeverity;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an integer severity (0-4) or severity name")
            }

            fn visit_u64<E>(self, value: u64) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                match value {
                    0 | 1 => Ok(DiagnosticSeverity::Error),
                    2 => Ok(DiagnosticSeverity::Warning),
                    3 => Ok(DiagnosticSeverity::Information),
                    4 => Ok(DiagnosticSeverity::Hint),
                    _ => Err(E::custom(format!("invalid diagnostic severity: {}", value))),
                }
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
                match value.to_ascii_lowercase().as_str() {
                    "error" => Ok(DiagnosticSeverity::Error),
                    "warning" => Ok(DiagnosticSeverity::Warning),
                    "information" | "info" => Ok(DiagnosticSeverity::Information),
                    "hint" => Ok(DiagnosticSeverity::Hint),
                    _ => Err(E::custom(format!("invalid diagnostic severity string: {}", value))),
                }
            }
        }

        deserializer.deserialize_any(SeverityVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

impl LspPosition {
    pub const fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

impl LspRange {
    pub const fn new(start: LspPosition, end: LspPosition) -> Self {
        Self { start, end }
    }
}

/// A JSON-RPC 2.0 request identifier (integer or string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Integer(i64),
    String(String),
}

impl From<u64> for JsonRpcId {
    fn from(v: u64) -> Self {
        Self::Integer(v as i64)
    }
}

impl From<i64> for JsonRpcId {
    fn from(v: i64) -> Self {
        Self::Integer(v)
    }
}

impl From<String> for JsonRpcId {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for JsonRpcId {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}

/// JSON-RPC 2.0 / LSP 3.17 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl JsonRpcError {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const SERVER_CANCELLED: i64 = -32802;
    pub const CONTENT_MODIFIED: i64 = -32801;
    pub const REQUEST_CANCELLED: i64 = -32800;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            Self::METHOD_NOT_FOUND,
            format!("Method not found: {}", method),
        )
    }

    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(Self::INVALID_PARAMS, msg)
    }

    pub fn internal_error(msg: impl Into<String>) -> Self {
        Self::new(Self::INTERNAL_ERROR, msg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LspLocation {
    pub uri: String,
    pub range: LspRange,
}

impl<'de> Deserialize<'de> for LspLocation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = serde_json::Value::deserialize(deserializer)?;
        let Some(obj) = val.as_object() else {
            return Err(serde::de::Error::custom("expected Location or LocationLink object"));
        };

        // Standard LSP Location: { uri, range }
        if let (Some(uri), Some(range_val)) = (obj.get("uri").and_then(|u| u.as_str()), obj.get("range")) {
            let range: LspRange =
                serde_json::from_value(range_val.clone()).map_err(serde::de::Error::custom)?;
            return Ok(Self {
                uri: uri.to_string(),
                range,
            });
        }

        // LSP LocationLink: { targetUri, targetRange, targetSelectionRange, originSelectionRange? }
        // Real servers send BOTH targetRange and targetSelectionRange; prefer targetSelectionRange.
        if let Some(target_uri) = obj.get("targetUri").and_then(|u| u.as_str()) {
            let range_val = obj
                .get("targetSelectionRange")
                .or_else(|| obj.get("targetRange"))
                .ok_or_else(|| {
                    serde::de::Error::custom(
                        "LocationLink missing 'targetSelectionRange' or 'targetRange'",
                    )
                })?;
            let range: LspRange =
                serde_json::from_value(range_val.clone()).map_err(serde::de::Error::custom)?;
            return Ok(Self {
                uri: target_uri.to_string(),
                range,
            });
        }

        Err(serde::de::Error::custom(
            "expected Location ({uri, range}) or LocationLink ({targetUri, targetRange/targetSelectionRange})",
        ))
    }
}

/// LSP 3.17 `LocationLink` representing a link between a source and target location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationLink {
    #[serde(
        rename = "originSelectionRange",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub origin_selection_range: Option<LspRange>,
    #[serde(rename = "targetUri")]
    pub target_uri: String,
    #[serde(rename = "targetRange")]
    pub target_range: LspRange,
    #[serde(rename = "targetSelectionRange")]
    pub target_selection_range: LspRange,
}

impl LocationLink {
    pub fn to_location(&self) -> LspLocation {
        LspLocation {
            uri: self.target_uri.clone(),
            range: self.target_selection_range,
        }
    }
}

/// LSP 3.17 `Location | Location[] | LocationLink[]` response union.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum GotoDefinitionResponse {
    Scalar(LspLocation),
    Array(Vec<LspLocation>),
    Link(Vec<LocationLink>),
}

impl GotoDefinitionResponse {
    pub fn into_locations(self) -> Vec<LspLocation> {
        match self {
            Self::Scalar(loc) => vec![loc],
            Self::Array(locs) => locs,
            Self::Link(links) => links.into_iter().map(|l| l.to_location()).collect(),
        }
    }

    pub fn into_location_links(self) -> Vec<LocationLink> {
        match self {
            Self::Scalar(loc) => vec![LocationLink {
                origin_selection_range: None,
                target_uri: loc.uri,
                target_range: loc.range,
                target_selection_range: loc.range,
            }],
            Self::Array(locs) => locs
                .into_iter()
                .map(|loc| LocationLink {
                    origin_selection_range: None,
                    target_uri: loc.uri,
                    target_range: loc.range,
                    target_selection_range: loc.range,
                })
                .collect(),
            Self::Link(links) => links,
        }
    }
}

impl<'de> Deserialize<'de> for GotoDefinitionResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = serde_json::Value::deserialize(deserializer)?;
        match &val {
            serde_json::Value::Array(arr) => {
                if arr.is_empty() {
                    return Ok(Self::Array(Vec::new()));
                }
                // Detect LocationLink[] by checking for targetUri on first element
                if arr.iter().all(|v| v.get("targetUri").is_some()) {
                    let mut links = Vec::with_capacity(arr.len());
                    for item in arr {
                        if let Ok(link) = serde_json::from_value::<LocationLink>(item.clone()) {
                            links.push(link);
                        } else if let Ok(loc) = serde_json::from_value::<LspLocation>(item.clone()) {
                            links.push(LocationLink {
                                origin_selection_range: None,
                                target_uri: loc.uri,
                                target_range: loc.range,
                                target_selection_range: loc.range,
                            });
                        }
                    }
                    return Ok(Self::Link(links));
                }
                let locs: Vec<LspLocation> =
                    serde_json::from_value(val).map_err(serde::de::Error::custom)?;
                Ok(Self::Array(locs))
            }
            serde_json::Value::Object(map) => {
                if map.contains_key("targetUri") {
                    if let Ok(link) = serde_json::from_value::<LocationLink>(val.clone()) {
                        return Ok(Self::Link(vec![link]));
                    }
                }
                let loc: LspLocation =
                    serde_json::from_value(val).map_err(serde::de::Error::custom)?;
                Ok(Self::Scalar(loc))
            }
            _ => Err(serde::de::Error::custom(
                "expected Location, Location[], or LocationLink[]",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DiagnosticCode {
    String(String),
    Integer(i64),
}

impl std::fmt::Display for DiagnosticCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiagnosticCode::String(s) => write!(f, "{}", s),
            DiagnosticCode::Integer(i) => write!(f, "{}", i),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub range: LspRange,
    pub severity: Option<DiagnosticSeverity>,
    pub message: String,
    pub source: Option<String>,
    #[serde(default)]
    pub code: Option<DiagnosticCode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishDiagnosticsParams {
    pub uri: String,
    #[serde(default)]
    pub version: Option<i32>,
    pub diagnostics: Vec<LspDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CompletionItemKind {
    Text = 1,
    Method = 2,
    Function = 3,
    Constructor = 4,
    Field = 5,
    Variable = 6,
    Class = 7,
    Interface = 8,
    Module = 9,
    Property = 10,
    Unit = 11,
    Value = 12,
    Enum = 13,
    Keyword = 14,
    Snippet = 15,
    Color = 16,
    File = 17,
    Reference = 18,
    Folder = 19,
    EnumMember = 20,
    Constant = 21,
    Struct = 22,
    Event = 23,
    Operator = 24,
    TypeParameter = 25,
}

impl CompletionItemKind {
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Text),
            2 => Some(Self::Method),
            3 => Some(Self::Function),
            4 => Some(Self::Constructor),
            5 => Some(Self::Field),
            6 => Some(Self::Variable),
            7 => Some(Self::Class),
            8 => Some(Self::Interface),
            9 => Some(Self::Module),
            10 => Some(Self::Property),
            11 => Some(Self::Unit),
            12 => Some(Self::Value),
            13 => Some(Self::Enum),
            14 => Some(Self::Keyword),
            15 => Some(Self::Snippet),
            16 => Some(Self::Color),
            17 => Some(Self::File),
            18 => Some(Self::Reference),
            19 => Some(Self::Folder),
            20 => Some(Self::EnumMember),
            21 => Some(Self::Constant),
            22 => Some(Self::Struct),
            23 => Some(Self::Event),
            24 => Some(Self::Operator),
            25 => Some(Self::TypeParameter),
            _ => None,
        }
    }
}

impl Serialize for CompletionItemKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for CompletionItemKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = u8::deserialize(deserializer)?;
        Self::from_u8(val).ok_or_else(|| serde::de::Error::custom(format!("invalid CompletionItemKind: {}", val)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InsertTextFormat {
    PlainText = 1,
    Snippet = 2,
}

impl Serialize for InsertTextFormat {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for InsertTextFormat {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match u8::deserialize(deserializer)? {
            1 => Ok(Self::PlainText),
            2 => Ok(Self::Snippet),
            other => Err(serde::de::Error::custom(format!(
                "invalid InsertTextFormat: {}",
                other
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LspCompletionItem {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<CompletionItemKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_documentation",
        skip_serializing_if = "Option::is_none"
    )]
    pub documentation: Option<String>,
    #[serde(rename = "insertText", alias = "insert_text", skip_serializing_if = "Option::is_none")]
    pub insert_text: Option<String>,
    #[serde(rename = "insertTextFormat", default, skip_serializing_if = "Option::is_none")]
    pub insert_text_format: Option<InsertTextFormat>,
    #[serde(rename = "filterText", alias = "filter_text", skip_serializing_if = "Option::is_none")]
    pub filter_text: Option<String>,
    #[serde(rename = "sortText", alias = "sort_text", skip_serializing_if = "Option::is_none")]
    pub sort_text: Option<String>,
    #[serde(rename = "textEdit", default, skip_serializing_if = "Option::is_none")]
    pub text_edit: Option<LspTextEdit>,
    #[serde(rename = "additionalTextEdits", default, skip_serializing_if = "Option::is_none")]
    pub additional_text_edits: Option<Vec<LspTextEdit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<LspCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

pub fn deserialize_documentation<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s)),
        Some(serde_json::Value::Object(map)) => {
            if let Some(serde_json::Value::String(val)) = map.get("value") {
                Ok(Some(val.clone()))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

impl LspCompletionItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            ..Default::default()
        }
    }

    pub fn with_kind(mut self, kind: CompletionItemKind) -> Self {
        self.kind = Some(kind);
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_doc(mut self, doc: impl Into<String>) -> Self {
        self.documentation = Some(doc.into());
        self
    }

    pub fn with_insert_text(mut self, insert_text: impl Into<String>) -> Self {
        self.insert_text = Some(insert_text.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CompletionList {
    #[serde(rename = "isIncomplete", default)]
    pub is_incomplete: bool,
    pub items: Vec<LspCompletionItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CompletionTriggerKind {
    Invoked = 1,
    TriggerCharacter = 2,
    TriggerForIncompleteCompletions = 3,
}

impl CompletionTriggerKind {
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Invoked),
            2 => Some(Self::TriggerCharacter),
            3 => Some(Self::TriggerForIncompleteCompletions),
            _ => None,
        }
    }
}

impl Serialize for CompletionTriggerKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for CompletionTriggerKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = u8::deserialize(deserializer)?;
        Self::from_u8(val).ok_or_else(|| serde::de::Error::custom(format!("invalid CompletionTriggerKind: {}", val)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionContext {
    #[serde(rename = "triggerKind")]
    pub trigger_kind: CompletionTriggerKind,
    #[serde(rename = "triggerCharacter", skip_serializing_if = "Option::is_none")]
    pub trigger_character: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkupKind {
    PlainText,
    Markdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkupContent {
    pub kind: MarkupKind,
    pub value: String,
}

impl MarkupContent {
    pub fn markdown(val: impl Into<String>) -> Self {
        Self {
            kind: MarkupKind::Markdown,
            value: val.into(),
        }
    }

    pub fn plain_text(val: impl Into<String>) -> Self {
        Self {
            kind: MarkupKind::PlainText,
            value: val.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hover {
    #[serde(deserialize_with = "deserialize_markup_content")]
    pub contents: MarkupContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<LspRange>,
}

pub fn deserialize_optional_markup_content<'de, D>(
    deserializer: D,
) -> Result<Option<MarkupContent>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    Ok(Some(parse_markup_value(v)))
}

fn parse_markup_value(val: serde_json::Value) -> MarkupContent {
    match val {
        serde_json::Value::String(s) => MarkupContent::markdown(s),
        serde_json::Value::Object(map) => {
            let kind_str = map.get("kind").and_then(|k| k.as_str()).unwrap_or("markdown");
            let kind = if kind_str.eq_ignore_ascii_case("plaintext") {
                MarkupKind::PlainText
            } else {
                MarkupKind::Markdown
            };
            let value = map
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            MarkupContent { kind, value }
        }
        serde_json::Value::Array(arr) => {
            let mut combined = String::new();
            for item in arr {
                match item {
                    serde_json::Value::String(s) => {
                        if !combined.is_empty() {
                            combined.push_str("\n\n");
                        }
                        combined.push_str(&s);
                    }
                    serde_json::Value::Object(map) => {
                        if let Some(val) = map.get("value").and_then(|v| v.as_str()) {
                            if !combined.is_empty() {
                                combined.push_str("\n\n");
                            }
                            if let Some(lang) = map.get("language").and_then(|l| l.as_str()) {
                                combined.push_str(&format!("```{}\n{}\n```", lang, val));
                            } else {
                                combined.push_str(val);
                            }
                        }
                    }
                    _ => {}
                }
            }
            MarkupContent::markdown(combined)
        }
        _ => MarkupContent::markdown(""),
    }
}

pub fn deserialize_markup_content<'de, D>(deserializer: D) -> Result<MarkupContent, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(parse_markup_value(val))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextDocumentItem {
    pub uri: String,
    #[serde(rename = "languageId")]
    pub language_id: String,
    pub version: i32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionedTextDocumentIdentifier {
    pub uri: String,
    pub version: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextDocumentIdentifier {
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextDocumentContentChangeEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<LspRange>,
    #[serde(rename = "rangeLength", skip_serializing_if = "Option::is_none")]
    pub range_length: Option<u32>,
    pub text: String,
}

impl TextDocumentContentChangeEvent {
    pub fn full(text: impl Into<String>) -> Self {
        Self {
            range: None,
            range_length: None,
            text: text.into(),
        }
    }

    pub fn incremental(range: LspRange, text: impl Into<String>) -> Self {
        Self {
            range: Some(range),
            range_length: None,
            text: text.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DidOpenTextDocumentParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DidChangeTextDocumentParams {
    #[serde(rename = "textDocument")]
    pub text_document: VersionedTextDocumentIdentifier,
    #[serde(rename = "contentChanges")]
    pub content_changes: Vec<TextDocumentContentChangeEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DidCloseTextDocumentParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DidSaveTextDocumentParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// LSP 3.17 `TextDocumentSyncKind` integer enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum TextDocumentSyncKind {
    None = 0,
    #[default]
    Full = 1,
    Incremental = 2,
}

impl TextDocumentSyncKind {
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            0 => Some(Self::None),
            1 => Some(Self::Full),
            2 => Some(Self::Incremental),
            _ => None,
        }
    }
}

impl Serialize for TextDocumentSyncKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for TextDocumentSyncKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = u8::deserialize(deserializer)?;
        Self::from_u8(val).ok_or_else(|| {
            serde::de::Error::custom(format!("invalid TextDocumentSyncKind: {}", val))
        })
    }
}

/// Computes a minimal incremental LSP `TextDocumentContentChangeEvent` (with UTF-16 code unit
/// column offsets per LSP 3.17) between `old_text` and `new_text`.
/// Returns `None` if both texts are identical.
pub fn compute_incremental_change(
    old_text: &str,
    new_text: &str,
) -> Option<TextDocumentContentChangeEvent> {
    if old_text == new_text {
        return None;
    }

    let old_bytes = old_text.as_bytes();
    let new_bytes = new_text.as_bytes();

    // Common UTF-8 prefix on char boundaries
    let mut prefix = 0usize;
    let min_len = old_bytes.len().min(new_bytes.len());
    while prefix < min_len && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old_text.is_char_boundary(prefix) || !new_text.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    // Common UTF-8 suffix on char boundaries (not overlapping prefix)
    let mut old_end = old_bytes.len();
    let mut new_end = new_bytes.len();
    while old_end > prefix && new_end > prefix && old_bytes[old_end - 1] == new_bytes[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while old_end < old_bytes.len()
        && (!old_text.is_char_boundary(old_end) || !new_text.is_char_boundary(new_end))
    {
        old_end += 1;
        new_end += 1;
    }

    let start_pos = byte_offset_to_lsp_position(old_text, prefix);
    let end_pos = byte_offset_to_lsp_position(old_text, old_end);
    let inserted = &new_text[prefix..new_end];

    Some(TextDocumentContentChangeEvent::incremental(
        LspRange::new(start_pos, end_pos),
        inserted,
    ))
}

/// Converts a UTF-8 byte offset in `text` to an LSP `LspPosition` (0-based line, UTF-16 character).
pub fn byte_offset_to_lsp_position(text: &str, byte_offset: usize) -> LspPosition {
    let clamped = byte_offset.min(text.len());
    let mut line = 0u32;
    let mut col_utf16 = 0u32;
    let mut idx = 0usize;
    for ch in text.chars() {
        if idx >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            col_utf16 = 0;
        } else {
            col_utf16 += ch.len_utf16() as u32;
        }
        idx += ch.len_utf8();
    }
    LspPosition::new(line, col_utf16)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ClientCapabilities {
    #[serde(rename = "textDocument", alias = "text_document", default)]
    pub text_document: Option<serde_json::Value>,
    #[serde(default)]
    pub workspace: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<serde_json::Value>,
    #[serde(rename = "notebookDocument", default, skip_serializing_if = "Option::is_none")]
    pub notebook_document: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general: Option<serde_json::Value>,
}

impl ClientCapabilities {
    pub fn default_phase9() -> Self {
        Self::default_lsp_3_17()
    }

    /// Full LSP 3.17 client capabilities advertisement.
    pub fn default_lsp_3_17() -> Self {
        Self {
            text_document: Some(serde_json::json!({
                "synchronization": {
                    "dynamicRegistration": true,
                    "didSave": true,
                    "willSave": false,
                    "willSaveWaitUntil": false
                },
                "completion": {
                    "dynamicRegistration": true,
                    "completionItem": {
                        "snippetSupport": true,
                        "documentationFormat": ["markdown", "plaintext"],
                        "resolveSupport": {
                            "properties": ["documentation", "detail", "additionalTextEdits"]
                        }
                    }
                },
                "hover": {
                    "dynamicRegistration": true,
                    "contentFormat": ["markdown", "plaintext"]
                },
                "signatureHelp": {
                    "dynamicRegistration": true,
                    "signatureInformation": {
                        "documentationFormat": ["markdown", "plaintext"],
                        "parameterInformation": {
                            "labelOffsetSupport": true
                        },
                        "activeParameterSupport": true
                    }
                },
                "declaration": { "dynamicRegistration": true, "linkSupport": true },
                "definition": { "dynamicRegistration": true, "linkSupport": true },
                "typeDefinition": { "dynamicRegistration": true, "linkSupport": true },
                "implementation": { "dynamicRegistration": true, "linkSupport": true },
                "references": { "dynamicRegistration": true },
                "documentHighlight": { "dynamicRegistration": true },
                "documentSymbol": {
                    "dynamicRegistration": true,
                    "hierarchicalDocumentSymbolSupport": true
                },
                "codeAction": {
                    "dynamicRegistration": true,
                    "isPreferredSupport": true,
                    "dataSupport": true,
                    "resolveSupport": { "properties": ["edit", "command"] },
                    "codeActionLiteralSupport": {
                        "codeActionKind": {
                            "valueSet": [
                                "", "quickfix", "refactor", "refactor.extract",
                                "refactor.inline", "refactor.rewrite",
                                "source", "source.organizeImports", "source.fixAll"
                            ]
                        }
                    }
                },
                "codeLens": { "dynamicRegistration": true },
                "documentLink": { "dynamicRegistration": true, "tooltipSupport": true },
                "colorProvider": { "dynamicRegistration": true },
                "formatting": { "dynamicRegistration": true },
                "rangeFormatting": { "dynamicRegistration": true },
                "onTypeFormatting": { "dynamicRegistration": true },
                "rename": { "dynamicRegistration": true, "prepareSupport": true },
                "foldingRange": { "dynamicRegistration": true, "lineFoldingOnly": false },
                "selectionRange": { "dynamicRegistration": true },
                "linkedEditingRange": { "dynamicRegistration": true },
                "semanticTokens": {
                    "dynamicRegistration": true,
                    "requests": {
                        "range": true,
                        "full": { "delta": true }
                    },
                    "tokenTypes": [
                        "namespace", "type", "class", "enum", "interface", "struct",
                        "typeParameter", "parameter", "variable", "property", "enumMember",
                        "event", "function", "method", "macro", "keyword", "modifier",
                        "comment", "string", "number", "regexp", "operator", "decorator"
                    ],
                    "tokenModifiers": [
                        "declaration", "definition", "readonly", "static", "deprecated",
                        "abstract", "async", "modification", "documentation", "defaultLibrary"
                    ],
                    "formats": ["relative"]
                },
                "inlayHint": {
                    "dynamicRegistration": true,
                    "resolveSupport": { "properties": ["tooltip", "textEdits", "label.tooltip", "label.location", "label.command"] }
                },
                "diagnostic": {
                    "dynamicRegistration": true,
                    "relatedDocumentSupport": true
                },
                "callHierarchy": { "dynamicRegistration": true },
                "typeHierarchy": { "dynamicRegistration": true }
            })),
            workspace: Some(serde_json::json!({
                "applyEdit": true,
                "configuration": true,
                "didChangeConfiguration": { "dynamicRegistration": true },
                "didChangeWatchedFiles": { "dynamicRegistration": true },
                "executeCommand": { "dynamicRegistration": true },
                "workspaceEdit": {
                    "documentChanges": true,
                    "resourceOperations": ["create", "rename", "delete"]
                },
                "workspaceFolders": true,
                "symbol": { "dynamicRegistration": true },
                "semanticTokens": { "refreshSupport": true },
                "inlayHint": { "refreshSupport": true },
                "codeLens": { "refreshSupport": true },
                "diagnostics": { "refreshSupport": true },
                "foldingRange": { "refreshSupport": true },
                "fileOperations": {
                    "dynamicRegistration": true,
                    "didCreate": true,
                    "willCreate": true,
                    "didRename": true,
                    "willRename": true,
                    "didDelete": true,
                    "willDelete": true
                }
            })),
            window: Some(serde_json::json!({
                "workDoneProgress": true,
                "showMessage": {
                    "messageActionItem": { "additionalPropertiesSupport": true }
                },
                "showDocument": { "support": true }
            })),
            notebook_document: Some(serde_json::json!({
                "synchronization": {
                    "dynamicRegistration": true,
                    "executionSummarySupport": true
                }
            })),
            general: Some(serde_json::json!({
                "positionEncodings": ["utf-16"]
            })),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InitializeParams {
    #[serde(rename = "processId")]
    pub process_id: Option<u32>,
    #[serde(rename = "rootUri")]
    pub root_uri: Option<String>,
    #[serde(rename = "workspaceFolders", default)]
    pub workspace_folders: Option<Vec<WorkspaceFolder>>,
    pub capabilities: ClientCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFolder {
    pub uri: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspaceFoldersChangeEvent {
    #[serde(default)]
    pub added: Vec<WorkspaceFolder>,
    #[serde(default)]
    pub removed: Vec<WorkspaceFolder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DidChangeWorkspaceFoldersParams {
    pub event: WorkspaceFoldersChangeEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum SymbolKind {
    File = 1,
    Module = 2,
    Namespace = 3,
    Package = 4,
    Class = 5,
    Method = 6,
    Property = 7,
    Field = 8,
    Constructor = 9,
    Enum = 10,
    Interface = 11,
    Function = 12,
    Variable = 13,
    Constant = 14,
    String = 15,
    Number = 16,
    Boolean = 17,
    Array = 18,
    Object = 19,
    Key = 20,
    Null = 21,
    EnumMember = 22,
    Struct = 23,
    Event = 24,
    Operator = 25,
    TypeParameter = 26,
}

impl<'de> Deserialize<'de> for SymbolKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct KindVisitor;
        impl<'de> serde::de::Visitor<'de> for KindVisitor {
            type Value = SymbolKind;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an integer symbol kind (1-26) or kind name")
            }

            fn visit_u64<E>(self, value: u64) -> Result<SymbolKind, E>
            where
                E: serde::de::Error,
            {
                match value {
                    1 => Ok(SymbolKind::File),
                    2 => Ok(SymbolKind::Module),
                    3 => Ok(SymbolKind::Namespace),
                    4 => Ok(SymbolKind::Package),
                    5 => Ok(SymbolKind::Class),
                    6 => Ok(SymbolKind::Method),
                    7 => Ok(SymbolKind::Property),
                    8 => Ok(SymbolKind::Field),
                    9 => Ok(SymbolKind::Constructor),
                    10 => Ok(SymbolKind::Enum),
                    11 => Ok(SymbolKind::Interface),
                    12 => Ok(SymbolKind::Function),
                    13 => Ok(SymbolKind::Variable),
                    14 => Ok(SymbolKind::Constant),
                    15 => Ok(SymbolKind::String),
                    16 => Ok(SymbolKind::Number),
                    17 => Ok(SymbolKind::Boolean),
                    18 => Ok(SymbolKind::Array),
                    19 => Ok(SymbolKind::Object),
                    20 => Ok(SymbolKind::Key),
                    21 => Ok(SymbolKind::Null),
                    22 => Ok(SymbolKind::EnumMember),
                    23 => Ok(SymbolKind::Struct),
                    24 => Ok(SymbolKind::Event),
                    25 => Ok(SymbolKind::Operator),
                    26 => Ok(SymbolKind::TypeParameter),
                    _ => Ok(SymbolKind::Variable),
                }
            }

            fn visit_i64<E>(self, value: i64) -> Result<SymbolKind, E>
            where
                E: serde::de::Error,
            {
                self.visit_u64(value as u64)
            }

            fn visit_str<E>(self, value: &str) -> Result<SymbolKind, E>
            where
                E: serde::de::Error,
            {
                match value.to_ascii_lowercase().as_str() {
                    "file" => Ok(SymbolKind::File),
                    "module" => Ok(SymbolKind::Module),
                    "namespace" => Ok(SymbolKind::Namespace),
                    "package" => Ok(SymbolKind::Package),
                    "class" => Ok(SymbolKind::Class),
                    "method" => Ok(SymbolKind::Method),
                    "property" => Ok(SymbolKind::Property),
                    "field" => Ok(SymbolKind::Field),
                    "constructor" => Ok(SymbolKind::Constructor),
                    "enum" => Ok(SymbolKind::Enum),
                    "interface" => Ok(SymbolKind::Interface),
                    "function" => Ok(SymbolKind::Function),
                    "variable" => Ok(SymbolKind::Variable),
                    "constant" => Ok(SymbolKind::Constant),
                    "string" => Ok(SymbolKind::String),
                    "number" => Ok(SymbolKind::Number),
                    "boolean" => Ok(SymbolKind::Boolean),
                    "array" => Ok(SymbolKind::Array),
                    "object" => Ok(SymbolKind::Object),
                    "key" => Ok(SymbolKind::Key),
                    "null" => Ok(SymbolKind::Null),
                    "enummember" => Ok(SymbolKind::EnumMember),
                    "struct" => Ok(SymbolKind::Struct),
                    "event" => Ok(SymbolKind::Event),
                    "operator" => Ok(SymbolKind::Operator),
                    "typeparameter" => Ok(SymbolKind::TypeParameter),
                    _ => Ok(SymbolKind::Variable),
                }
            }
        }

        deserializer.deserialize_any(KindVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolInformation {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(default)]
    pub tags: Option<Vec<u32>>,
    #[serde(default)]
    pub deprecated: Option<bool>,
    pub location: LspLocation,
    #[serde(rename = "containerName", default)]
    pub container_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentSymbol {
    pub name: String,
    #[serde(default)]
    pub detail: Option<String>,
    pub kind: SymbolKind,
    #[serde(default)]
    pub tags: Option<Vec<u32>>,
    #[serde(default)]
    pub deprecated: Option<bool>,
    pub range: LspRange,
    #[serde(rename = "selectionRange")]
    pub selection_range: LspRange,
    #[serde(default)]
    pub children: Option<Vec<DocumentSymbol>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspaceSymbolParams {
    pub query: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSymbolParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattingOptions {
    #[serde(rename = "tabSize")]
    pub tab_size: u32,
    #[serde(rename = "insertSpaces")]
    pub insert_spaces: bool,
    #[serde(default, rename = "trimTrailingWhitespace", skip_serializing_if = "Option::is_none")]
    pub trim_trailing_whitespace: Option<bool>,
    #[serde(default, rename = "insertFinalNewline", skip_serializing_if = "Option::is_none")]
    pub insert_final_newline: Option<bool>,
    #[serde(default, rename = "trimFinalNewlines", skip_serializing_if = "Option::is_none")]
    pub trim_final_newlines: Option<bool>,
}

impl FormattingOptions {
    pub const fn new(tab_size: u32, insert_spaces: bool) -> Self {
        Self {
            tab_size,
            insert_spaces,
            trim_trailing_whitespace: None,
            insert_final_newline: None,
            trim_final_newlines: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentFormattingParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    pub options: FormattingOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspTextEdit {
    pub range: LspRange,
    #[serde(rename = "newText")]
    pub new_text: String,
}

impl LspTextEdit {
    pub fn new(range: LspRange, new_text: impl Into<String>) -> Self {
        Self {
            range,
            new_text: new_text.into(),
        }
    }
}

pub struct CodeActionKind;

impl CodeActionKind {
    pub const EMPTY: &'static str = "";
    pub const QUICKFIX: &'static str = "quickfix";
    pub const REFACTOR: &'static str = "refactor";
    pub const REFACTOR_EXTRACT: &'static str = "refactor.extract";
    pub const REFACTOR_INLINE: &'static str = "refactor.inline";
    pub const REFACTOR_REWRITE: &'static str = "refactor.rewrite";
    pub const SOURCE: &'static str = "source";
    pub const SOURCE_ORGANIZE_IMPORTS: &'static str = "source.organizeImports";
    pub const SOURCE_FIX_ALL: &'static str = "source.fixAll";
}

/// LSP 3.17 `CodeActionTriggerKind` — serialized as JSON integer (`Invoked = 1`, `Automatic = 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CodeActionTriggerKind {
    Invoked = 1,
    Automatic = 2,
}

impl CodeActionTriggerKind {
    pub const fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Invoked),
            2 => Some(Self::Automatic),
            _ => None,
        }
    }
}

impl Serialize for CodeActionTriggerKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for CodeActionTriggerKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = CodeActionTriggerKind;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("integer 1 (Invoked) or 2 (Automatic)")
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match v {
                    1 => Ok(CodeActionTriggerKind::Invoked),
                    2 => Ok(CodeActionTriggerKind::Automatic),
                    _ => Err(E::custom(format!("invalid CodeActionTriggerKind: {}", v))),
                }
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                self.visit_u64(v as u64)
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match v.to_ascii_lowercase().as_str() {
                    "invoked" => Ok(CodeActionTriggerKind::Invoked),
                    "automatic" => Ok(CodeActionTriggerKind::Automatic),
                    _ => Err(E::custom(format!("invalid CodeActionTriggerKind: {}", v))),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CodeActionContext {
    pub diagnostics: Vec<LspDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<String>>,
    #[serde(default, rename = "triggerKind", skip_serializing_if = "Option::is_none")]
    pub trigger_kind: Option<CodeActionTriggerKind>,
}

impl CodeActionContext {
    pub fn new(diagnostics: Vec<LspDiagnostic>) -> Self {
        Self {
            diagnostics,
            only: None,
            trigger_kind: Some(CodeActionTriggerKind::Invoked),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeActionParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    pub range: LspRange,
    pub context: CodeActionContext,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LspCommand {
    pub title: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<serde_json::Value>>,
}

impl LspCommand {
    pub fn new(title: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            command: command.into(),
            arguments: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionalVersionedTextDocumentIdentifier {
    pub uri: String,
    #[serde(default)]
    pub version: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextDocumentEdit {
    #[serde(rename = "textDocument")]
    pub text_document: OptionalVersionedTextDocumentIdentifier,
    pub edits: Vec<LspTextEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum DocumentChange {
    Edit(TextDocumentEdit),
    CreateFile { uri: String },
    RenameFile { old_uri: String, new_uri: String },
    DeleteFile { uri: String },
}

impl<'de> Deserialize<'de> for DocumentChange {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = serde_json::Value::deserialize(deserializer)?;
        let Some(obj) = val.as_object() else {
            return Err(serde::de::Error::custom("expected DocumentChange object"));
        };
        if let Some(kind) = obj.get("kind").and_then(|k| k.as_str()) {
            match kind {
                "create" => {
                    let uri = obj
                        .get("uri")
                        .and_then(|u| u.as_str())
                        .ok_or_else(|| serde::de::Error::custom("CreateFile missing 'uri'"))?;
                    return Ok(DocumentChange::CreateFile {
                        uri: uri.to_string(),
                    });
                }
                "rename" => {
                    let old_uri = obj
                        .get("oldUri")
                        .and_then(|u| u.as_str())
                        .ok_or_else(|| serde::de::Error::custom("RenameFile missing 'oldUri'"))?;
                    let new_uri = obj
                        .get("newUri")
                        .and_then(|u| u.as_str())
                        .ok_or_else(|| serde::de::Error::custom("RenameFile missing 'newUri'"))?;
                    return Ok(DocumentChange::RenameFile {
                        old_uri: old_uri.to_string(),
                        new_uri: new_uri.to_string(),
                    });
                }
                "delete" => {
                    let uri = obj
                        .get("uri")
                        .and_then(|u| u.as_str())
                        .ok_or_else(|| serde::de::Error::custom("DeleteFile missing 'uri'"))?;
                    return Ok(DocumentChange::DeleteFile {
                        uri: uri.to_string(),
                    });
                }
                other => {
                    return Err(serde::de::Error::custom(format!(
                        "Unknown DocumentChange kind '{}'",
                        other
                    )));
                }
            }
        }
        let edit: TextDocumentEdit =
            serde_json::from_value(val).map_err(serde::de::Error::custom)?;
        Ok(DocumentChange::Edit(edit))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceEdit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<HashMap<String, Vec<LspTextEdit>>>,
    #[serde(rename = "documentChanges", default, skip_serializing_if = "Option::is_none")]
    pub document_changes: Option<Vec<DocumentChange>>,
}

impl WorkspaceEdit {
    pub fn new() -> Self {
        Self {
            changes: None,
            document_changes: None,
        }
    }

    pub fn with_changes(changes: HashMap<String, Vec<LspTextEdit>>) -> Self {
        Self {
            changes: Some(changes),
            document_changes: None,
        }
    }

    pub fn with_document_changes(document_changes: Vec<DocumentChange>) -> Self {
        Self {
            changes: None,
            document_changes: Some(document_changes),
        }
    }

    pub fn insert_edit(&mut self, uri: impl Into<String>, edit: LspTextEdit) {
        let uri = uri.into();
        let map = self.changes.get_or_insert_with(HashMap::new);
        map.entry(uri).or_default().push(edit);
    }

    /// Collect all per-URI text edits from both `changes` and `documentChanges`.
    pub fn all_text_edits(&self) -> HashMap<String, Vec<LspTextEdit>> {
        let mut combined: HashMap<String, Vec<LspTextEdit>> = HashMap::new();
        if let Some(changes) = &self.changes {
            for (uri, edits) in changes {
                combined.entry(uri.clone()).or_default().extend(edits.clone());
            }
        }
        if let Some(doc_changes) = &self.document_changes {
            for dc in doc_changes {
                if let DocumentChange::Edit(tde) = dc {
                    combined
                        .entry(tde.text_document.uri.clone())
                        .or_default()
                        .extend(tde.edits.clone());
                }
            }
        }
        combined
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParameterLabel {
    Simple(String),
    Offsets([u32; 2]),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParameterInformation {
    pub label: ParameterLabel,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_markup_content",
        skip_serializing_if = "Option::is_none"
    )]
    pub documentation: Option<MarkupContent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureInformation {
    pub label: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_markup_content",
        skip_serializing_if = "Option::is_none"
    )]
    pub documentation: Option<MarkupContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Vec<ParameterInformation>>,
    #[serde(rename = "activeParameter", default, skip_serializing_if = "Option::is_none")]
    pub active_parameter: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SignatureHelp {
    #[serde(default)]
    pub signatures: Vec<SignatureInformation>,
    #[serde(rename = "activeSignature", default, skip_serializing_if = "Option::is_none")]
    pub active_signature: Option<u32>,
    #[serde(rename = "activeParameter", default, skip_serializing_if = "Option::is_none")]
    pub active_parameter: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceContext {
    #[serde(rename = "includeDeclaration")]
    pub include_declaration: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrepareRenameResult {
    pub range: LspRange,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
}

impl<'de> Deserialize<'de> for PrepareRenameResult {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = serde_json::Value::deserialize(deserializer)?;
        if let Some(obj) = val.as_object() {
            if let Some(range_val) = obj.get("range") {
                let range: LspRange =
                    serde_json::from_value(range_val.clone()).map_err(serde::de::Error::custom)?;
                let placeholder = obj
                    .get("placeholder")
                    .and_then(|p| p.as_str())
                    .map(ToString::to_string);
                return Ok(Self { range, placeholder });
            }
        }
        let range: LspRange = serde_json::from_value(val).map_err(serde::de::Error::custom)?;
        Ok(Self {
            range,
            placeholder: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SemanticTokensLegend {
    #[serde(rename = "tokenTypes", default)]
    pub token_types: Vec<String>,
    #[serde(rename = "tokenModifiers", default)]
    pub token_modifiers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SemanticTokens {
    #[serde(rename = "resultId", default, skip_serializing_if = "Option::is_none")]
    pub result_id: Option<String>,
    #[serde(default)]
    pub data: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokensEdit {
    pub start: u32,
    #[serde(rename = "deleteCount")]
    pub delete_count: u32,
    #[serde(default)]
    pub data: Option<Vec<u32>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokensDelta {
    #[serde(rename = "resultId", default, skip_serializing_if = "Option::is_none")]
    pub result_id: Option<String>,
    #[serde(default)]
    pub edits: Vec<SemanticTokensEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSemanticToken {
    pub line: u32,
    pub start_char: u32,
    pub length: u32,
    pub token_type: String,
    pub modifiers: Vec<String>,
}

/// Decode LSP 3.17 relative 5-tuples `[deltaLine, deltaStartChar, length, tokenType, tokenModifiers]`
/// into absolute positions using `legend`. Incomplete trailing elements or unknown type indices
/// are safely skipped without panicking.
pub fn decode_semantic_tokens(
    data: &[u32],
    legend: &SemanticTokensLegend,
) -> Vec<DecodedSemanticToken> {
    let mut out = Vec::with_capacity(data.len() / 5);
    let mut cur_line: u32 = 0;
    let mut cur_char: u32 = 0;

    for chunk in data.as_chunks::<5>().0 {
        let delta_line = chunk[0];
        let delta_start = chunk[1];
        let length = chunk[2];
        let type_idx = chunk[3] as usize;
        let mod_bits = chunk[4];

        if delta_line > 0 {
            cur_line = cur_line.saturating_add(delta_line);
            cur_char = delta_start;
        } else {
            cur_char = cur_char.saturating_add(delta_start);
        }

        let Some(token_type) = legend.token_types.get(type_idx) else {
            continue;
        };

        let mut modifiers = Vec::new();
        for (bit, mod_name) in legend.token_modifiers.iter().enumerate() {
            if bit < 32 && (mod_bits & (1u32 << bit)) != 0 {
                modifiers.push(mod_name.clone());
            }
        }

        out.push(DecodedSemanticToken {
            line: cur_line,
            start_char: cur_char,
            length,
            token_type: token_type.clone(),
            modifiers,
        });
    }

    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InlayHintKind {
    Type = 1,
    Parameter = 2,
}

impl Serialize for InlayHintKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for InlayHintKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = u8::deserialize(deserializer)?;
        match val {
            1 => Ok(Self::Type),
            2 => Ok(Self::Parameter),
            _ => Err(serde::de::Error::custom(format!(
                "invalid InlayHintKind: {}",
                val
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InlayHintLabelPart {
    pub value: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_markup_content",
        skip_serializing_if = "Option::is_none"
    )]
    pub tooltip: Option<MarkupContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<LspLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<LspCommand>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InlayHintLabel {
    String(String),
    Parts(Vec<InlayHintLabelPart>),
}

impl InlayHintLabel {
    pub fn display_text(&self) -> String {
        match self {
            Self::String(s) => s.clone(),
            Self::Parts(parts) => parts.iter().map(|p| p.value.as_str()).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InlayHint {
    pub position: LspPosition,
    pub label: InlayHintLabel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<InlayHintKind>,
    #[serde(rename = "textEdits", default, skip_serializing_if = "Option::is_none")]
    pub text_edits: Option<Vec<LspTextEdit>>,
    #[serde(rename = "paddingLeft", default, skip_serializing_if = "Option::is_none")]
    pub padding_left: Option<bool>,
    #[serde(rename = "paddingRight", default, skip_serializing_if = "Option::is_none")]
    pub padding_right: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_markup_content",
        skip_serializing_if = "Option::is_none"
    )]
    pub tooltip: Option<MarkupContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeLens {
    pub range: LspRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<LspCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentLink {
    pub range: LspRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallHierarchyItem {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub uri: String,
    pub range: LspRange,
    #[serde(rename = "selectionRange")]
    pub selection_range: LspRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallHierarchyIncomingCall {
    pub from: CallHierarchyItem,
    #[serde(rename = "fromRanges", default)]
    pub from_ranges: Vec<LspRange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallHierarchyOutgoingCall {
    pub to: CallHierarchyItem,
    #[serde(rename = "fromRanges", default)]
    pub from_ranges: Vec<LspRange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeHierarchyItem {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub uri: String,
    pub range: LspRange,
    #[serde(rename = "selectionRange")]
    pub selection_range: LspRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeAction {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<LspDiagnostic>>,
    #[serde(default, rename = "isPreferred", skip_serializing_if = "Option::is_none")]
    pub is_preferred: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<WorkspaceEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<LspCommand>,
}

impl CodeAction {
    pub fn new(title: impl Into<String>, kind: Option<String>) -> Self {
        Self {
            title: title.into(),
            kind,
            diagnostics: None,
            is_preferred: None,
            edit: None,
            command: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ServerCapabilities {
    #[serde(rename = "textDocumentSync", default)]
    pub text_document_sync: Option<serde_json::Value>,
    #[serde(rename = "completionProvider", default)]
    pub completion_provider: Option<serde_json::Value>,
    #[serde(rename = "hoverProvider", default)]
    pub hover_provider: Option<serde_json::Value>,
    #[serde(rename = "declarationProvider", default)]
    pub declaration_provider: Option<serde_json::Value>,
    #[serde(rename = "definitionProvider", default)]
    pub definition_provider: Option<serde_json::Value>,
    #[serde(rename = "signatureHelpProvider", default)]
    pub signature_help_provider: Option<serde_json::Value>,
    #[serde(rename = "referencesProvider", default)]
    pub references_provider: Option<serde_json::Value>,
    #[serde(rename = "documentHighlightProvider", default)]
    pub document_highlight_provider: Option<serde_json::Value>,
    #[serde(rename = "documentSymbolProvider", default)]
    pub document_symbol_provider: Option<serde_json::Value>,
    #[serde(rename = "codeActionProvider", default)]
    pub code_action_provider: Option<serde_json::Value>,
    #[serde(rename = "implementationProvider", default)]
    pub implementation_provider: Option<serde_json::Value>,
    #[serde(rename = "typeDefinitionProvider", default)]
    pub type_definition_provider: Option<serde_json::Value>,
    #[serde(rename = "renameProvider", default)]
    pub rename_provider: Option<serde_json::Value>,
    #[serde(rename = "documentFormattingProvider", default)]
    pub document_formatting_provider: Option<serde_json::Value>,
    #[serde(rename = "documentRangeFormattingProvider", default)]
    pub document_range_formatting_provider: Option<serde_json::Value>,
    #[serde(rename = "documentOnTypeFormattingProvider", default)]
    pub document_on_type_formatting_provider: Option<serde_json::Value>,
    #[serde(rename = "foldingRangeProvider", default)]
    pub folding_range_provider: Option<serde_json::Value>,
    #[serde(rename = "selectionRangeProvider", default)]
    pub selection_range_provider: Option<serde_json::Value>,
    #[serde(rename = "linkedEditingRangeProvider", default)]
    pub linked_editing_range_provider: Option<serde_json::Value>,
    #[serde(rename = "colorProvider", default)]
    pub color_provider: Option<serde_json::Value>,
    #[serde(rename = "semanticTokensProvider", default)]
    pub semantic_tokens_provider: Option<serde_json::Value>,
    #[serde(rename = "inlayHintProvider", default)]
    pub inlay_hint_provider: Option<serde_json::Value>,
    #[serde(rename = "codeLensProvider", default)]
    pub code_lens_provider: Option<serde_json::Value>,
    #[serde(rename = "documentLinkProvider", default)]
    pub document_link_provider: Option<serde_json::Value>,
    #[serde(rename = "callHierarchyProvider", default)]
    pub call_hierarchy_provider: Option<serde_json::Value>,
    #[serde(rename = "typeHierarchyProvider", default)]
    pub type_hierarchy_provider: Option<serde_json::Value>,
    #[serde(rename = "diagnosticProvider", default)]
    pub diagnostic_provider: Option<serde_json::Value>,
    #[serde(rename = "workspaceSymbolProvider", default)]
    pub workspace_symbol_provider: Option<serde_json::Value>,
    #[serde(rename = "executeCommandProvider", default)]
    pub execute_command_provider: Option<serde_json::Value>,
    #[serde(rename = "notebookDocumentSync", default)]
    pub notebook_document_sync: Option<serde_json::Value>,
    #[serde(default)]
    pub workspace: Option<serde_json::Value>,
}

impl ServerCapabilities {
    pub fn semantic_tokens_legend(&self) -> Option<SemanticTokensLegend> {
        let provider = self.semantic_tokens_provider.as_ref()?;
        let legend_val = provider.get("legend")?;
        serde_json::from_value(legend_val.clone()).ok()
    }

    /// Resolves the server's `TextDocumentSyncKind` from either integer `0|1|2` or
    /// `TextDocumentSyncOptions { change: 0|1|2 }`.
    pub fn text_document_sync_kind(&self) -> TextDocumentSyncKind {
        let Some(sync) = self.text_document_sync.as_ref() else {
            return TextDocumentSyncKind::Full;
        };
        if let Some(n) = sync.as_u64() {
            return TextDocumentSyncKind::from_u8(n as u8).unwrap_or(TextDocumentSyncKind::Full);
        }
        if let Some(n) = sync.get("change").and_then(|c| c.as_u64()) {
            return TextDocumentSyncKind::from_u8(n as u8).unwrap_or(TextDocumentSyncKind::Full);
        }
        TextDocumentSyncKind::Full
    }

    pub fn supports_incremental_sync(&self) -> bool {
        self.text_document_sync_kind() == TextDocumentSyncKind::Incremental
    }

    pub fn save_include_text(&self) -> bool {
        self.text_document_sync
            .as_ref()
            .and_then(|s| s.get("save"))
            .and_then(|sv| sv.get("includeText"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
    }

    pub fn supports_pull_diagnostics(&self) -> bool {
        self.diagnostic_provider
            .as_ref()
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
    }

    pub fn supports_completion_resolve(&self) -> bool {
        self.completion_provider
            .as_ref()
            .and_then(|v| v.get("resolveProvider"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
    }

    pub fn supports_code_action_resolve(&self) -> bool {
        self.code_action_provider
            .as_ref()
            .and_then(|v| v.get("resolveProvider"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
    }

    pub fn supports_inlay_hint_resolve(&self) -> bool {
        self.inlay_hint_provider
            .as_ref()
            .and_then(|v| v.get("resolveProvider"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitializeResult {
    pub capabilities: ServerCapabilities,
}

// ============================================================================
// LSP 3.17 Protocol Extensions: Cancellation, Progress, Messages, Server->Client
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelParams {
    pub id: JsonRpcId,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProgressToken {
    Integer(i64),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDoneProgressCreateParams {
    pub token: ProgressToken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDoneProgressBegin {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percentage: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDoneProgressReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percentage: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkDoneProgressEnd {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum WorkDoneProgressValue {
    Begin(WorkDoneProgressBegin),
    Report(WorkDoneProgressReport),
    End(WorkDoneProgressEnd),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressParams {
    pub token: ProgressToken,
    pub value: WorkDoneProgressValue,
}

/// LSP 3.17 `MessageType` integer enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    Error = 1,
    Warning = 2,
    Info = 3,
    Log = 4,
    Debug = 5,
}

impl MessageType {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Error),
            2 => Some(Self::Warning),
            3 => Some(Self::Info),
            4 => Some(Self::Log),
            5 => Some(Self::Debug),
            _ => None,
        }
    }
}

impl Serialize for MessageType {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for MessageType {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = u8::deserialize(deserializer)?;
        Self::from_u8(val)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid MessageType: {}", val)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowMessageParams {
    #[serde(rename = "type")]
    pub typ: MessageType,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMessageParams {
    #[serde(rename = "type")]
    pub typ: MessageType,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageActionItem {
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowMessageRequestParams {
    #[serde(rename = "type")]
    pub typ: MessageType,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<MessageActionItem>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ConfigurationItem {
    #[serde(rename = "scopeUri", default, skip_serializing_if = "Option::is_none")]
    pub scope_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ConfigurationParams {
    #[serde(default)]
    pub items: Vec<ConfigurationItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Registration {
    pub id: String,
    pub method: String,
    #[serde(rename = "registerOptions", default, skip_serializing_if = "Option::is_none")]
    pub register_options: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RegistrationParams {
    #[serde(default)]
    pub registrations: Vec<Registration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unregistration {
    pub id: String,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UnregistrationParams {
    #[serde(default)]
    pub unregisterations: Vec<Unregistration>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyWorkspaceEditParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub edit: WorkspaceEdit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyWorkspaceEditResponse {
    pub applied: bool,
    #[serde(rename = "failureReason", default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(rename = "failedChange", default, skip_serializing_if = "Option::is_none")]
    pub failed_change: Option<u32>,
}

/// Server-initiated `workspace/*/refresh` notification kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LspRefreshKind {
    SemanticTokens,
    InlayHint,
    CodeLens,
    Diagnostic,
    FoldingRange,
}

// ============================================================================
// LSP 3.17 Language Features: Folding, Selection, Highlights, Linked Editing,
// Color, Range/OnType Formatting, Pull Diagnostics, Resolve, Workspace, FileOps, Notebooks
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldingRange {
    #[serde(rename = "startLine")]
    pub start_line: u32,
    #[serde(rename = "startCharacter", default, skip_serializing_if = "Option::is_none")]
    pub start_character: Option<u32>,
    #[serde(rename = "endLine")]
    pub end_line: u32,
    #[serde(rename = "endCharacter", default, skip_serializing_if = "Option::is_none")]
    pub end_character: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(rename = "collapsedText", default, skip_serializing_if = "Option::is_none")]
    pub collapsed_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldingRangeParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRange {
    pub range: LspRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Box<SelectionRange>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRangeParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    pub positions: Vec<LspPosition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DocumentHighlightKind {
    Text = 1,
    Read = 2,
    Write = 3,
}

impl Serialize for DocumentHighlightKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for DocumentHighlightKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match u8::deserialize(deserializer)? {
            1 => Ok(Self::Text),
            2 => Ok(Self::Read),
            3 => Ok(Self::Write),
            other => Err(serde::de::Error::custom(format!(
                "invalid DocumentHighlightKind: {}",
                other
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentHighlight {
    pub range: LspRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DocumentHighlightKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedEditingRanges {
    pub ranges: Vec<LspRange>,
    #[serde(rename = "wordPattern", default, skip_serializing_if = "Option::is_none")]
    pub word_pattern: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LspColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorInformation {
    pub range: LspRange,
    pub color: LspColor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorPresentation {
    pub label: String,
    #[serde(rename = "textEdit", default, skip_serializing_if = "Option::is_none")]
    pub text_edit: Option<LspTextEdit>,
    #[serde(rename = "additionalTextEdits", default, skip_serializing_if = "Option::is_none")]
    pub additional_text_edits: Option<Vec<LspTextEdit>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorPresentationParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    pub color: LspColor,
    pub range: LspRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRangeFormattingParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    pub range: LspRange,
    pub options: FormattingOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentOnTypeFormattingParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    pub position: LspPosition,
    pub ch: String,
    pub options: FormattingOptions,
}

/// Full CodeAction representation preserving LSP 3.17 `data` for `codeAction/resolve`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvableCodeAction {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<LspDiagnostic>>,
    #[serde(default, rename = "isPreferred", skip_serializing_if = "Option::is_none")]
    pub is_preferred: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<WorkspaceEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<LspCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl From<CodeAction> for ResolvableCodeAction {
    fn from(a: CodeAction) -> Self {
        Self {
            title: a.title,
            kind: a.kind,
            diagnostics: a.diagnostics,
            is_preferred: a.is_preferred,
            edit: a.edit,
            command: a.command,
            data: None,
        }
    }
}

impl From<ResolvableCodeAction> for CodeAction {
    fn from(a: ResolvableCodeAction) -> Self {
        Self {
            title: a.title,
            kind: a.kind,
            diagnostics: a.diagnostics,
            is_preferred: a.is_preferred,
            edit: a.edit,
            command: a.command,
        }
    }
}

// --- Pull Diagnostics (LSP 3.17) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentDiagnosticParams {
    #[serde(rename = "textDocument")]
    pub text_document: TextDocumentIdentifier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(rename = "previousResultId", default, skip_serializing_if = "Option::is_none")]
    pub previous_result_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DocumentDiagnosticReport {
    Full {
        #[serde(rename = "resultId", default, skip_serializing_if = "Option::is_none")]
        result_id: Option<String>,
        #[serde(default)]
        items: Vec<LspDiagnostic>,
        #[serde(rename = "relatedDocuments", default, skip_serializing_if = "Option::is_none")]
        related_documents: Option<HashMap<String, DocumentDiagnosticReport>>,
    },
    Unchanged {
        #[serde(rename = "resultId")]
        result_id: String,
        #[serde(rename = "relatedDocuments", default, skip_serializing_if = "Option::is_none")]
        related_documents: Option<HashMap<String, DocumentDiagnosticReport>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousResultId {
    pub uri: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspaceDiagnosticParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(rename = "previousResultIds", default)]
    pub previous_result_ids: Vec<PreviousResultId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum WorkspaceDocumentDiagnosticReport {
    Full {
        uri: String,
        #[serde(default)]
        version: Option<i64>,
        #[serde(rename = "resultId", default, skip_serializing_if = "Option::is_none")]
        result_id: Option<String>,
        #[serde(default)]
        items: Vec<LspDiagnostic>,
    },
    Unchanged {
        uri: String,
        #[serde(default)]
        version: Option<i64>,
        #[serde(rename = "resultId")]
        result_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WorkspaceDiagnosticReport {
    #[serde(default)]
    pub items: Vec<WorkspaceDocumentDiagnosticReport>,
}

// --- Workspace Configuration, Watched Files, ExecuteCommand, File Operations ---

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DidChangeConfigurationParams {
    pub settings: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FileChangeType {
    Created = 1,
    Changed = 2,
    Deleted = 3,
}

impl Serialize for FileChangeType {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for FileChangeType {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match u8::deserialize(deserializer)? {
            1 => Ok(Self::Created),
            2 => Ok(Self::Changed),
            3 => Ok(Self::Deleted),
            other => Err(serde::de::Error::custom(format!(
                "invalid FileChangeType: {}",
                other
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEvent {
    pub uri: String,
    #[serde(rename = "type")]
    pub typ: FileChangeType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DidChangeWatchedFilesParams {
    pub changes: Vec<FileEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecuteCommandParams {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCreate {
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFilesParams {
    pub files: Vec<FileCreate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRename {
    #[serde(rename = "oldUri")]
    pub old_uri: String,
    #[serde(rename = "newUri")]
    pub new_uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameFilesParams {
    pub files: Vec<FileRename>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDelete {
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteFilesParams {
    pub files: Vec<FileDelete>,
}

// --- Notebook Document Synchronization (LSP 3.17) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NotebookCellKind {
    Markup = 1,
    Code = 2,
}

impl Serialize for NotebookCellKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for NotebookCellKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match u8::deserialize(deserializer)? {
            1 => Ok(Self::Markup),
            2 => Ok(Self::Code),
            other => Err(serde::de::Error::custom(format!(
                "invalid NotebookCellKind: {}",
                other
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionSummary {
    #[serde(rename = "executionOrder")]
    pub execution_order: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookCell {
    pub kind: NotebookCellKind,
    pub document: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    #[serde(rename = "executionSummary", default, skip_serializing_if = "Option::is_none")]
    pub execution_summary: Option<ExecutionSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookDocument {
    pub uri: String,
    #[serde(rename = "notebookType")]
    pub notebook_type: String,
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    pub cells: Vec<NotebookCell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotebookDocumentIdentifier {
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionedNotebookDocumentIdentifier {
    pub version: i32,
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DidOpenNotebookDocumentParams {
    #[serde(rename = "notebookDocument")]
    pub notebook_document: NotebookDocument,
    #[serde(rename = "cellTextDocuments")]
    pub cell_text_documents: Vec<TextDocumentItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookCellArrayChange {
    pub start: u32,
    #[serde(rename = "deleteCount")]
    pub delete_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cells: Option<Vec<NotebookCell>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotebookDocumentCellChangeStructure {
    pub array: NotebookCellArrayChange,
    #[serde(rename = "didOpen", default, skip_serializing_if = "Option::is_none")]
    pub did_open: Option<Vec<TextDocumentItem>>,
    #[serde(rename = "didClose", default, skip_serializing_if = "Option::is_none")]
    pub did_close: Option<Vec<TextDocumentIdentifier>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotebookCellTextContentChange {
    pub document: VersionedTextDocumentIdentifier,
    pub changes: Vec<TextDocumentContentChangeEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NotebookDocumentCellChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure: Option<NotebookDocumentCellChangeStructure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Vec<NotebookCell>>,
    #[serde(rename = "textContent", default, skip_serializing_if = "Option::is_none")]
    pub text_content: Option<Vec<NotebookCellTextContentChange>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NotebookDocumentChangeEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cells: Option<NotebookDocumentCellChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DidChangeNotebookDocumentParams {
    #[serde(rename = "notebookDocument")]
    pub notebook_document: VersionedNotebookDocumentIdentifier,
    pub change: NotebookDocumentChangeEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DidSaveNotebookDocumentParams {
    #[serde(rename = "notebookDocument")]
    pub notebook_document: NotebookDocumentIdentifier,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DidCloseNotebookDocumentParams {
    #[serde(rename = "notebookDocument")]
    pub notebook_document: NotebookDocumentIdentifier,
    #[serde(rename = "cellTextDocuments")]
    pub cell_text_documents: Vec<TextDocumentIdentifier>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_completion_item_markup_documentation_deserialization() {
        let json_str = r#"{
            "label": "clone",
            "kind": 2,
            "documentation": {
                "kind": "markdown",
                "value": "Returns a copy of the value."
            }
        }"#;

        let item: LspCompletionItem = serde_json::from_str(json_str).expect("deserialize item");
        assert_eq!(item.label, "clone");
        assert_eq!(item.kind, Some(CompletionItemKind::Method));
        assert_eq!(
            item.documentation.as_deref(),
            Some("Returns a copy of the value.")
        );
    }

    #[test]
    fn test_hover_flexible_deserialization() {
        // 1. Plain string contents
        let json_str = r#"{"contents": "Simple hover"}"#;
        let hover: Hover = serde_json::from_str(json_str).expect("deserialize hover string");
        assert_eq!(hover.contents.value, "Simple hover");

        // 2. Marked string array
        let json_arr = r#"{"contents": [{"language": "rust", "value": "fn foo()"}, "doc text"]}"#;
        let hover_arr: Hover = serde_json::from_str(json_arr).expect("deserialize hover arr");
        assert!(hover_arr.contents.value.contains("```rust\nfn foo()\n```"));
        assert!(hover_arr.contents.value.contains("doc text"));
    }

    #[test]
    fn test_location_link_deserialization() {
        let json_str = r#"{
            "targetUri": "file:///path/to/file.rs",
            "targetSelectionRange": {
                "start": { "line": 10, "character": 4 },
                "end": { "line": 10, "character": 8 }
            }
        }"#;

        let loc: LspLocation = serde_json::from_str(json_str).expect("deserialize location link");
        assert_eq!(loc.uri, "file:///path/to/file.rs");
        assert_eq!(loc.range.start.line, 10);
        assert_eq!(loc.range.start.character, 4);
    }

    #[test]
    fn test_workspace_folders_and_symbols_deserialization() {
        let init_json = r#"{
            "rootUri": "file:///workspace",
            "workspaceFolders": [
                { "uri": "file:///workspace/backend", "name": "backend" },
                { "uri": "file:///workspace/frontend", "name": "frontend" }
            ],
            "capabilities": {}
        }"#;

        let init: InitializeParams = serde_json::from_str(init_json).expect("deserialize init");
        assert_eq!(init.workspace_folders.as_ref().map(|v| v.len()), Some(2));
        assert_eq!(init.workspace_folders.as_ref().unwrap()[0].name, "backend");

        let sym_json = r#"{
            "name": "calculate_total",
            "kind": 12,
            "location": {
                "uri": "file:///workspace/backend/src/calc.rs",
                "range": {
                    "start": { "line": 42, "character": 3 },
                    "end": { "line": 50, "character": 4 }
                }
            },
            "containerName": "Calculator"
        }"#;

        let sym: SymbolInformation = serde_json::from_str(sym_json).expect("deserialize symbol");
        assert_eq!(sym.name, "calculate_total");
        assert_eq!(sym.kind, SymbolKind::Function);
        assert_eq!(sym.container_name.as_deref(), Some("Calculator"));
    }

    #[test]
    fn test_formatting_types_serde() {
        let opts = FormattingOptions {
            tab_size: 4,
            insert_spaces: true,
            trim_trailing_whitespace: Some(true),
            insert_final_newline: Some(true),
            trim_final_newlines: Some(false),
        };
        let json_str = serde_json::to_string(&opts).expect("serialize formatting options");
        assert!(json_str.contains("\"tabSize\":4"));
        assert!(json_str.contains("\"insertSpaces\":true"));
        assert!(json_str.contains("\"trimTrailingWhitespace\":true"));

        let deserialized: FormattingOptions = serde_json::from_str(&json_str).expect("deserialize formatting options");
        assert_eq!(deserialized, opts);

        let edit = LspTextEdit::new(
            LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 5)),
            "hello",
        );
        let edit_json = serde_json::to_string(&edit).expect("serialize edit");
        assert!(edit_json.contains("\"newText\":\"hello\""));
        let edit_deser: LspTextEdit = serde_json::from_str(&edit_json).expect("deserialize edit");
        assert_eq!(edit_deser, edit);

        let params = DocumentFormattingParams {
            text_document: TextDocumentIdentifier {
                uri: "file:///test.rs".to_string(),
            },
            options: opts,
        };
        let params_json = serde_json::to_string(&params).expect("serialize params");
        let params_deser: DocumentFormattingParams = serde_json::from_str(&params_json).expect("deserialize params");
        assert_eq!(params_deser, params);
    }

    #[test]
    fn test_code_action_types_serde() {
        let mut changes = HashMap::new();
        changes.insert(
            "file:///src/main.rs".to_string(),
            vec![LspTextEdit::new(
                LspRange::new(LspPosition::new(1, 0), LspPosition::new(1, 10)),
                "let x = 42;",
            )],
        );
        let ws_edit = WorkspaceEdit::with_changes(changes);

        let action = CodeAction {
            title: "Replace with let binding".to_string(),
            kind: Some(CodeActionKind::QUICKFIX.to_string()),
            diagnostics: Some(vec![LspDiagnostic {
                range: LspRange::new(LspPosition::new(1, 0), LspPosition::new(1, 10)),
                severity: Some(DiagnosticSeverity::Warning),
                code: Some(DiagnosticCode::String("unused_variable".to_string())),
                source: Some("rust-analyzer".to_string()),
                message: "unused variable".to_string(),
            }]),
            is_preferred: Some(true),
            edit: Some(ws_edit),
            command: Some(LspCommand::new("Apply Fix", "rustcode.applyFix")),
        };

        let action_json = serde_json::to_string(&action).expect("serialize code action");
        assert!(action_json.contains("\"title\":\"Replace with let binding\""));
        assert!(action_json.contains("\"isPreferred\":true"));

        let action_deser: CodeAction = serde_json::from_str(&action_json).expect("deserialize code action");
        assert_eq!(action_deser.title, "Replace with let binding");
        assert_eq!(action_deser.kind.as_deref(), Some(CodeActionKind::QUICKFIX));
        assert!(action_deser.edit.is_some());
        assert_eq!(
            action_deser.edit.as_ref().unwrap().changes.as_ref().unwrap().get("file:///src/main.rs").unwrap().len(),
            1
        );
    }

    #[test]
    fn test_phase9_m1_lsp_types_serde_and_semantic_decoding() {
        // SignatureHelp with offset label and string docs
        let sig_json = r#"{
            "signatures": [{
                "label": "fn add(a: i32, b: i32) -> i32",
                "documentation": "Adds two numbers",
                "parameters": [
                    { "label": [7, 13], "documentation": { "kind": "markdown", "value": "First arg" } },
                    { "label": "b: i32" }
                ]
            }],
            "activeSignature": 0,
            "activeParameter": 1
        }"#;
        let sig: SignatureHelp = serde_json::from_str(sig_json).expect("SignatureHelp serde");
        assert_eq!(sig.signatures.len(), 1);
        assert_eq!(sig.active_parameter, Some(1));
        assert_eq!(
            sig.signatures[0].parameters.as_ref().unwrap()[0].label,
            ParameterLabel::Offsets([7, 13])
        );

        // PrepareRenameResult both object and bare LspRange
        let pr_obj: PrepareRenameResult = serde_json::from_str(
            r#"{"range":{"start":{"line":1,"character":2},"end":{"line":1,"character":5}},"placeholder":"foo"}"#,
        )
        .expect("PrepareRename object");
        assert_eq!(pr_obj.placeholder.as_deref(), Some("foo"));
        let pr_range: PrepareRenameResult = serde_json::from_str(
            r#"{"start":{"line":3,"character":0},"end":{"line":3,"character":4}}"#,
        )
        .expect("PrepareRename bare range");
        assert_eq!(pr_range.range.start.line, 3);
        assert!(pr_range.placeholder.is_none());

        // WorkspaceEdit with both changes and documentChanges
        let ws_json = r#"{
            "changes": {
                "file:///a.rs": [{ "range": { "start": {"line":0,"character":0}, "end": {"line":0,"character":3} }, "newText": "bar" }]
            },
            "documentChanges": [
                {
                    "textDocument": { "uri": "file:///b.rs", "version": 1 },
                    "edits": [{ "range": { "start": {"line":2,"character":4}, "end": {"line":2,"character":7} }, "newText": "bar" }]
                },
                { "kind": "create", "uri": "file:///c.rs" }
            ]
        }"#;
        let ws: WorkspaceEdit = serde_json::from_str(ws_json).expect("WorkspaceEdit documentChanges");
        let all = ws.all_text_edits();
        assert_eq!(all.get("file:///a.rs").unwrap().len(), 1);
        assert_eq!(all.get("file:///b.rs").unwrap().len(), 1);

        // Semantic tokens decoding
        let legend = SemanticTokensLegend {
            token_types: vec!["function".into(), "variable".into()],
            token_modifiers: vec!["declaration".into(), "readonly".into()],
        };
        let raw = vec![
            0, 4, 3, 0, 1, // line 0, col 4, len 3, function, declaration
            2, 2, 5, 1, 2, // line 2, col 2, len 5, variable, readonly
            0, 8, 2, 99, 0, // invalid token_type -> safely skipped
            1, 0, // incomplete trailing -> safely ignored
        ];
        let decoded = decode_semantic_tokens(&raw, &legend);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].line, 0);
        assert_eq!(decoded[0].start_char, 4);
        assert_eq!(decoded[0].token_type, "function");
        assert_eq!(decoded[0].modifiers, vec!["declaration".to_string()]);
        assert_eq!(decoded[1].line, 2);
        assert_eq!(decoded[1].start_char, 2);
        assert_eq!(decoded[1].token_type, "variable");
        assert_eq!(decoded[1].modifiers, vec!["readonly".to_string()]);

        // InlayHint label string + parts
        let hint: InlayHint = serde_json::from_str(
            r#"{"position":{"line":1,"character":10},"label":[{"value":": i32"}],"kind":1,"paddingLeft":true}"#,
        )
        .expect("InlayHint parts");
        assert_eq!(hint.label.display_text(), ": i32");
        assert_eq!(hint.kind, Some(InlayHintKind::Type));

        // ServerCapabilities legend extraction & ClientCapabilities
        let caps: ServerCapabilities = serde_json::from_str(
            r#"{"semanticTokensProvider":{"legend":{"tokenTypes":["type"],"tokenModifiers":["static"]}}}"#,
        )
        .expect("ServerCapabilities");
        assert_eq!(caps.semantic_tokens_legend().unwrap().token_types, vec!["type".to_string()]);
        let client_caps = ClientCapabilities::default_phase9();
        assert!(client_caps.text_document.is_some());
    }
}
