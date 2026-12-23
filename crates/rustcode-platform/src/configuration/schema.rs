//! JSON Schema validation and deprecation diagnostics for VS Code-compatible configuration settings.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// JSON Schema type constraint for a configuration property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingType {
    String,
    Number,
    Integer,
    Boolean,
    Array,
    Object,
    Null,
    Any,
    OneOf(Vec<SettingType>),
}

impl SettingType {
    pub fn matches(&self, val: &Value) -> bool {
        match self {
            SettingType::Any => true,
            SettingType::Null => val.is_null(),
            SettingType::Boolean => val.is_boolean(),
            SettingType::String => val.is_string(),
            SettingType::Number => val.is_number(),
            SettingType::Integer => match val {
                Value::Number(n) => {
                    n.is_i64()
                        || n.is_u64()
                        || n.as_f64()
                            .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
                }
                _ => false,
            },
            SettingType::Array => val.is_array(),
            SettingType::Object => val.is_object(),
            SettingType::OneOf(types) => types.iter().any(|t| t.matches(val)),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            SettingType::String => "string".to_string(),
            SettingType::Number => "number".to_string(),
            SettingType::Integer => "integer".to_string(),
            SettingType::Boolean => "boolean".to_string(),
            SettingType::Array => "array".to_string(),
            SettingType::Object => "object".to_string(),
            SettingType::Null => "null".to_string(),
            SettingType::Any => "any".to_string(),
            SettingType::OneOf(ts) => ts
                .iter()
                .map(SettingType::display_name)
                .collect::<Vec<_>>()
                .join(" | "),
        }
    }

    pub fn from_json_type_value(v: &Value) -> Self {
        match v {
            Value::String(s) => match s.as_str() {
                "string" => SettingType::String,
                "number" => SettingType::Number,
                "integer" => SettingType::Integer,
                "boolean" => SettingType::Boolean,
                "array" => SettingType::Array,
                "object" => SettingType::Object,
                "null" => SettingType::Null,
                _ => SettingType::Any,
            },
            Value::Array(arr) => {
                let types: Vec<SettingType> =
                    arr.iter().map(Self::from_json_type_value).collect();
                if types.is_empty() {
                    SettingType::Any
                } else {
                    SettingType::OneOf(types)
                }
            }
            _ => SettingType::Any,
        }
    }
}

/// Severity of a schema validation finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ValidationSeverity {
    Warning,
    Error,
}

/// Machine-readable diagnostic category for configuration validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchemaDiagnosticCode {
    TypeMismatch,
    InvalidEnumValue,
    BelowMinimum,
    AboveMaximum,
    TooShort,
    TooLong,
    InvalidArrayItem,
    Deprecated,
}

/// Single diagnostic produced while validating settings against registered JSON schemas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaValidationDiagnostic {
    pub key: String,
    pub severity: ValidationSeverity,
    pub code: SchemaDiagnosticCode,
    pub message: String,
}

/// Schema metadata for a single configuration setting key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingSchema {
    pub key: String,
    pub value_type: SettingType,
    pub default: Option<Value>,
    pub description: Option<String>,
    pub enum_values: Option<Vec<Value>>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub items_type: Option<Box<SettingType>>,
    pub deprecation_message: Option<String>,
    pub markdown_deprecation_message: Option<String>,
    pub restricted: bool,
}

impl SettingSchema {
    pub fn new(key: impl Into<String>, value_type: SettingType) -> Self {
        Self {
            key: key.into(),
            value_type,
            default: None,
            description: None,
            enum_values: None,
            minimum: None,
            maximum: None,
            min_length: None,
            max_length: None,
            items_type: None,
            deprecation_message: None,
            markdown_deprecation_message: None,
            restricted: false,
        }
    }

    pub fn with_default(mut self, default: Value) -> Self {
        self.default = Some(default);
        self
    }

    pub fn with_items_type(mut self, items_type: SettingType) -> Self {
        self.items_type = Some(Box::new(items_type));
        self
    }

    pub fn with_enum(mut self, values: Vec<Value>) -> Self {
        self.enum_values = Some(values);
        self
    }

    pub fn with_range(mut self, min: Option<f64>, max: Option<f64>) -> Self {
        self.minimum = min;
        self.maximum = max;
        self
    }

    pub fn with_deprecation(mut self, msg: impl Into<String>) -> Self {
        self.deprecation_message = Some(msg.into());
        self
    }

    pub fn with_markdown_deprecation(mut self, msg: impl Into<String>) -> Self {
        self.markdown_deprecation_message = Some(msg.into());
        self
    }

    pub fn with_restricted(mut self, restricted: bool) -> Self {
        self.restricted = restricted;
        self
    }

    /// Parse a VS Code `contributes.configuration.properties[key]` JSON schema entry.
    pub fn from_json_schema(key: impl Into<String>, schema: &Value) -> Self {
        let obj = schema.as_object();
        let value_type = obj
            .and_then(|m| m.get("type"))
            .map(SettingType::from_json_type_value)
            .unwrap_or(SettingType::Any);
        let default = obj.and_then(|m| m.get("default")).cloned();
        let description = obj
            .and_then(|m| m.get("description").or_else(|| m.get("markdownDescription")))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let enum_values = obj
            .and_then(|m| m.get("enum"))
            .and_then(Value::as_array)
            .cloned();
        let minimum = obj.and_then(|m| m.get("minimum")).and_then(Value::as_f64);
        let maximum = obj.and_then(|m| m.get("maximum")).and_then(Value::as_f64);
        let min_length = obj
            .and_then(|m| m.get("minLength"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let max_length = obj
            .and_then(|m| m.get("maxLength"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let items_type = obj
            .and_then(|m| m.get("items"))
            .and_then(|items| items.get("type"))
            .map(SettingType::from_json_type_value)
            .map(Box::new);
        let deprecation_message = obj
            .and_then(|m| m.get("deprecationMessage"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let markdown_deprecation_message = obj
            .and_then(|m| m.get("markdownDeprecationMessage"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let restricted = obj
            .and_then(|m| m.get("restricted"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        Self {
            key: key.into(),
            value_type,
            default,
            description,
            enum_values,
            minimum,
            maximum,
            min_length,
            max_length,
            items_type,
            deprecation_message,
            markdown_deprecation_message,
            restricted,
        }
    }

    /// Validate a concrete value against this schema and emit all applicable diagnostics.
    pub fn validate(&self, val: &Value) -> Vec<SchemaValidationDiagnostic> {
        let mut diags = Vec::new();

        if let Some(msg) = self
            .markdown_deprecation_message
            .as_deref()
            .or(self.deprecation_message.as_deref())
        {
            diags.push(SchemaValidationDiagnostic {
                key: self.key.clone(),
                severity: ValidationSeverity::Warning,
                code: SchemaDiagnosticCode::Deprecated,
                message: format!("Setting '{}' is deprecated: {}", self.key, msg),
            });
        }

        if !self.value_type.matches(val) {
            diags.push(SchemaValidationDiagnostic {
                key: self.key.clone(),
                severity: ValidationSeverity::Error,
                code: SchemaDiagnosticCode::TypeMismatch,
                message: format!(
                    "Incorrect type for '{}'. Expected {}.",
                    self.key,
                    self.value_type.display_name()
                ),
            });
            return diags;
        }

        if let Some(ref allowed) = self.enum_values {
            let matched = allowed.iter().any(|candidate| json_eq_numeric(candidate, val));
            if !matched {
                diags.push(SchemaValidationDiagnostic {
                    key: self.key.clone(),
                    severity: ValidationSeverity::Error,
                    code: SchemaDiagnosticCode::InvalidEnumValue,
                    message: format!(
                        "Value {} is not accepted for '{}'. Allowed values: {:?}.",
                        val, self.key, allowed
                    ),
                });
            }
        }

        if let Some(num) = val.as_f64() {
            if let Some(min) = self.minimum {
                if num < min {
                    diags.push(SchemaValidationDiagnostic {
                        key: self.key.clone(),
                        severity: ValidationSeverity::Error,
                        code: SchemaDiagnosticCode::BelowMinimum,
                        message: format!(
                            "Value {} for '{}' is below minimum {}.",
                            num, self.key, min
                        ),
                    });
                }
            }
            if let Some(max) = self.maximum {
                if num > max {
                    diags.push(SchemaValidationDiagnostic {
                        key: self.key.clone(),
                        severity: ValidationSeverity::Error,
                        code: SchemaDiagnosticCode::AboveMaximum,
                        message: format!(
                            "Value {} for '{}' exceeds maximum {}.",
                            num, self.key, max
                        ),
                    });
                }
            }
        }

        if let Some(s) = val.as_str() {
            let char_len = s.chars().count();
            if let Some(min_len) = self.min_length {
                if char_len < min_len {
                    diags.push(SchemaValidationDiagnostic {
                        key: self.key.clone(),
                        severity: ValidationSeverity::Error,
                        code: SchemaDiagnosticCode::TooShort,
                        message: format!(
                            "String for '{}' is shorter than minimum length {}.",
                            self.key, min_len
                        ),
                    });
                }
            }
            if let Some(max_len) = self.max_length {
                if char_len > max_len {
                    diags.push(SchemaValidationDiagnostic {
                        key: self.key.clone(),
                        severity: ValidationSeverity::Error,
                        code: SchemaDiagnosticCode::TooLong,
                        message: format!(
                            "String for '{}' exceeds maximum length {}.",
                            self.key, max_len
                        ),
                    });
                }
            }
        }

        if let (Some(arr), Some(item_ty)) = (val.as_array(), self.items_type.as_deref()) {
            for (idx, item) in arr.iter().enumerate() {
                if !item_ty.matches(item) {
                    diags.push(SchemaValidationDiagnostic {
                        key: self.key.clone(),
                        severity: ValidationSeverity::Error,
                        code: SchemaDiagnosticCode::InvalidArrayItem,
                        message: format!(
                            "Array item {} of '{}' has incorrect type. Expected {}.",
                            idx,
                            self.key,
                            item_ty.display_name()
                        ),
                    });
                }
            }
        }

        diags
    }
}

fn json_eq_numeric(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => match (na.as_f64(), nb.as_f64()) {
            (Some(fa), Some(fb)) => fa == fb,
            _ => na == nb,
        },
        _ => a == b,
    }
}

/// Registry of JSON schemas for built-in and extension-contributed configuration settings.
#[derive(Debug, Clone, Default)]
pub struct ConfigurationSchemaRegistry {
    schemas: HashMap<String, SettingSchema>,
}

impl ConfigurationSchemaRegistry {
    /// Build a registry pre-seeded with schemas for built-in RustCode / VS Code settings.
    pub fn with_builtin_schemas() -> Self {
        let mut reg = Self::default();
        let builtins = [
            SettingSchema::new("editor.fontSize", SettingType::Number).with_range(Some(6.0), Some(100.0)),
            SettingSchema::new("editor.tabSize", SettingType::Integer).with_range(Some(1.0), Some(16.0)),
            SettingSchema::new("editor.insertSpaces", SettingType::Boolean),
            SettingSchema::new("editor.wordWrap", SettingType::String).with_enum(vec![
                json!("off"),
                json!("on"),
                json!("wordWrapColumn"),
                json!("bounded"),
            ]),
            SettingSchema::new("editor.wordWrapColumn", SettingType::Integer)
                .with_range(Some(1.0), Some(10000.0)),
            SettingSchema::new("editor.maxTokenizationLineLength", SettingType::Integer)
                .with_range(Some(0.0), None),
            SettingSchema::new("editor.lineNumbers", SettingType::String).with_enum(vec![
                json!("on"),
                json!("off"),
                json!("relative"),
                json!("interval"),
            ]),
            SettingSchema::new("editor.cursorStyle", SettingType::String).with_enum(vec![
                json!("line"),
                json!("block"),
                json!("underline"),
                json!("line-thin"),
                json!("block-outline"),
                json!("underline-thin"),
            ]),
            SettingSchema::new("editor.renderWhitespace", SettingType::String).with_enum(vec![
                json!("none"),
                json!("boundary"),
                json!("selection"),
                json!("trailing"),
                json!("all"),
            ]),
            SettingSchema::new("editor.autoSave", SettingType::String)
                .with_enum(vec![
                    json!("off"),
                    json!("afterDelay"),
                    json!("onFocusChange"),
                    json!("onWindowChange"),
                ])
                .with_deprecation("Use 'files.autoSave' instead."),
            SettingSchema::new("files.autoSave", SettingType::String).with_enum(vec![
                json!("off"),
                json!("afterDelay"),
                json!("onFocusChange"),
                json!("onWindowChange"),
            ]),
            SettingSchema::new("files.autoGuessEncoding", SettingType::Boolean),
            SettingSchema::new("files.enableTrash", SettingType::Boolean),
            SettingSchema::new("files.hotExit", SettingType::String).with_enum(vec![
                json!("off"),
                json!("onExit"),
                json!("onExitAndWindowClose"),
            ]),
            SettingSchema::new("files.eol", SettingType::String).with_enum(vec![
                json!("\n"),
                json!("\r\n"),
                json!("auto"),
            ]),
            SettingSchema::new("files.exclude", SettingType::Object),
            SettingSchema::new("files.watcherExclude", SettingType::Object),
            SettingSchema::new("files.associations", SettingType::Object),
            SettingSchema::new("search.exclude", SettingType::Object),
            SettingSchema::new("workbench.sideBar.location", SettingType::String)
                .with_enum(vec![json!("left"), json!("right")]),
            SettingSchema::new("workbench.activityBar.location", SettingType::String).with_enum(vec![
                json!("default"),
                json!("top"),
                json!("bottom"),
                json!("hidden"),
            ]),
            SettingSchema::new("editor.showFoldingControls", SettingType::String)
                .with_default(json!("mouseover"))
                .with_enum(vec![json!("always"), json!("never"), json!("mouseover")]),
            SettingSchema::new("workbench.experimental.modernUI", SettingType::Boolean)
                .with_default(json!(true)),
            SettingSchema::new(
                "workbench.experimental.modernUIUppercaseViewHeaders",
                SettingType::Boolean,
            )
            .with_default(json!(false)),
            SettingSchema::new("workbench.experimental.modernUIEditorTabStyle", SettingType::String)
                .with_default(json!("connected"))
                .with_enum(vec![json!("connected"), json!("pill")]),
            SettingSchema::new("window.density.layout", SettingType::String)
                .with_default(json!("default"))
                .with_enum(vec![json!("default"), json!("compact")]),
            SettingSchema::new("workbench.statusBar.visible", SettingType::Boolean)
                .with_default(json!(true)),
            SettingSchema::new("workbench.editor.labelFormat", SettingType::String)
                .with_default(json!("default"))
                .with_enum(vec![
                    json!("default"),
                    json!("short"),
                    json!("medium"),
                    json!("long"),
                ]),
            SettingSchema::new("workbench.colorTheme", SettingType::String),
            SettingSchema::new("workbench.colorCustomizations", SettingType::Object),
            SettingSchema::new("editor.tokenColorCustomizations", SettingType::Object),
            SettingSchema::new("editor.semanticTokenColorCustomizations", SettingType::Object),
            SettingSchema::new(
                "explorer.autoReveal",
                SettingType::OneOf(vec![SettingType::Boolean, SettingType::String]),
            )
            .with_enum(vec![json!(true), json!(false), json!("focusNoScroll")]),
            SettingSchema::new("explorer.sortOrder", SettingType::String).with_enum(vec![
                json!("default"),
                json!("mixed"),
                json!("filesFirst"),
                json!("type"),
                json!("modified"),
                json!("foldersNestsFiles"),
            ]),
            SettingSchema::new("terminal.integrated.fontSize", SettingType::Number)
                .with_range(Some(6.0), Some(100.0)),
            SettingSchema::new("terminal.integrated.commandsToSkipShell", SettingType::Array)
                .with_items_type(SettingType::String)
                .with_default(json!([])),
            SettingSchema::new("terminal.integrated.sendKeybindingsToShell", SettingType::Boolean)
                .with_default(json!(false)),
            SettingSchema::new("terminal.integrated.allowChords", SettingType::Boolean)
                .with_default(json!(true)),
            SettingSchema::new("terminal.integrated.shell.linux", SettingType::String)
                .with_restricted(true)
                .with_markdown_deprecation(
                    "Use `terminal.integrated.defaultProfile.linux` and `terminal.integrated.profiles.linux` instead.",
                ),
            SettingSchema::new("terminal.integrated.shell.windows", SettingType::String)
                .with_restricted(true)
                .with_markdown_deprecation(
                    "Use `terminal.integrated.defaultProfile.windows` and `terminal.integrated.profiles.windows` instead.",
                ),
            SettingSchema::new("window.zoomLevel", SettingType::Number)
                .with_range(Some(-8.0), Some(8.0)),
            SettingSchema::new("breadcrumbs.enabled", SettingType::Boolean),
            SettingSchema::new("security.workspace.trust.banner", SettingType::String)
                .with_default(json!("untilDismissed"))
                .with_enum(vec![
                    json!("always"),
                    json!("untilDismissed"),
                    json!("never"),
                ])
                .with_restricted(true),
        ];

        for schema in builtins {
            reg.register(schema);
        }
        reg
    }

    pub fn register(&mut self, schema: SettingSchema) {
        self.schemas.insert(schema.key.clone(), schema);
    }

    pub fn register_from_json_properties(&mut self, props: &Map<String, Value>) {
        for (key, val) in props {
            if !key.trim().is_empty() && val.is_object() {
                self.register(SettingSchema::from_json_schema(key.trim(), val));
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&SettingSchema> {
        self.schemas.get(key)
    }

    pub fn validate_setting(&self, key: &str, value: &Value) -> Vec<SchemaValidationDiagnostic> {
        match self.schemas.get(key) {
            Some(schema) => schema.validate(value),
            None => Vec::new(),
        }
    }

    /// Validate all settings inside a JSON configuration layer (including `[language]` override blocks).
    pub fn validate_settings_object(&self, root: &Value) -> Vec<SchemaValidationDiagnostic> {
        let mut out = Vec::new();
        if let Some(map) = root.as_object() {
            self.validate_map(map, "", &mut out);
        }
        out
    }

    fn validate_map(
        &self,
        map: &Map<String, Value>,
        prefix: &str,
        out: &mut Vec<SchemaValidationDiagnostic>,
    ) {
        for (k, v) in map {
            // Recurse into `[language]` override blocks with empty prefix.
            if prefix.is_empty() && super::parse_language_override_key(k).is_some() {
                if let Some(lang_map) = v.as_object() {
                    self.validate_map(lang_map, "", out);
                }
                continue;
            }
            let full_key = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            if let Some(schema) = self.schemas.get(&full_key) {
                out.extend(schema.validate(v));
                continue;
            }
            if let Some(child) = v.as_object() {
                self.validate_map(child, &full_key, out);
            }
        }
    }
}
