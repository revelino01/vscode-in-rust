//! Visual Settings UI — mirrors VS Code's `Ctrl+,` Settings editor.
//!
//! Provides a searchable, categorised settings editor with User / Workspace / Folder scope tabs,
//! `[language]` overrides, full VS Code `@modified`/`@ext:`/`@id:`/`@lang:`/`@tag:`/`@feature:`
//! filters, extension-contributed schemas, Restricted Mode notices, deprecation & validation badges,
//! rich Array / Object-table / Color / Enum / Number / Bool editors, comment-preserving JSONC
//! persistence, and an `"Open Settings (JSON)"` toolbar action.

pub mod editors;

pub use editors::{
    apply_settings_jsonc_batch, feature_prefixes, parse_hex_color, parse_object_table_value,
    save_scoped_settings_to_disk, update_language_override_in_config, ParsedSettingsQuery,
    SettingsScope,
};

use parking_lot::RwLock;
use rustcode_platform::configuration::{
    ConfigurationService, SchemaDiagnosticCode, SchemaValidationDiagnostic, SettingSchema,
    SettingType, ValidationSeverity,
};
use rustcode_platform::render::{
    CursorShape, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, KeyEvent,
    MouseButton, Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

// ── Value type ──────────────────────────────────────────────────────────────

/// The kind of value a setting holds.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsValueType {
    Bool,
    String,
    Number,
    Enum(Vec<String>),
    Object,
    Array,
    Color,
}

// ── Category tree ────────────────────────────────────────────────────────────

/// A category node in the left-hand navigation tree.
#[derive(Debug, Clone)]
pub struct SettingsCategory {
    pub id: String,
    pub label: String,
    pub children: Vec<SettingsCategory>,
}

impl SettingsCategory {
    pub fn leaf(id: &str, label: &str) -> Self {
        Self { id: id.to_owned(), label: label.to_owned(), children: vec![] }
    }
    pub fn group(id: &str, label: &str, children: Vec<Self>) -> Self {
        Self { id: id.to_owned(), label: label.to_owned(), children }
    }
}

// ── Settings item ────────────────────────────────────────────────────────────

/// A single setting with its schema metadata and current value.
#[derive(Debug, Clone)]
pub struct SettingsItem {
    pub key: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub value_type: SettingsValueType,
    pub current_value: Value,
    pub default_value: Value,
    pub markdown_description: Option<String>,
    pub enum_descriptions: Vec<String>,
    pub deprecation_message: Option<String>,
    pub extension_id: Option<String>,
    pub tags: Vec<String>,
    pub restricted: bool,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub is_integer: bool,
}

impl SettingsItem {
    /// Build a [`SettingsItem`] from an extension-contributed `contributes.configuration` JSON property object.
    pub fn from_contributed_property(category: &str, key: &str, prop: &Value) -> Self {
        let format_str = prop.get("format").and_then(Value::as_str).unwrap_or("");
        let is_color_format =
            format_str.eq_ignore_ascii_case("color-hex") || format_str.eq_ignore_ascii_case("color");
        let type_str = prop.get("type").and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            Value::Array(arr) => arr.iter().find_map(Value::as_str),
            _ => None,
        });
        let is_integer = type_str == Some("integer");

        let value_type = if let Some(variants) = prop.get("enum").and_then(|v| v.as_array()) {
            let options: Vec<String> = variants
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            if options.is_empty() {
                SettingsValueType::String
            } else {
                SettingsValueType::Enum(options)
            }
        } else if is_color_format {
            SettingsValueType::Color
        } else {
            match type_str {
                Some("boolean") => SettingsValueType::Bool,
                Some("number") | Some("integer") => SettingsValueType::Number,
                Some("array") => SettingsValueType::Array,
                Some("object") => SettingsValueType::Object,
                _ => match prop.get("default") {
                    Some(Value::Bool(_)) => SettingsValueType::Bool,
                    Some(Value::Number(_)) => SettingsValueType::Number,
                    Some(Value::Array(_)) => SettingsValueType::Array,
                    Some(Value::Object(_)) => SettingsValueType::Object,
                    _ => SettingsValueType::String,
                },
            }
        };
        let default = prop.get("default").cloned().unwrap_or_else(|| match &value_type {
            SettingsValueType::Bool => Value::Bool(false),
            SettingsValueType::Number => Value::from(0),
            SettingsValueType::Enum(opts) => {
                Value::String(opts.first().cloned().unwrap_or_default())
            }
            SettingsValueType::Object => serde_json::json!({}),
            SettingsValueType::Array => serde_json::json!([]),
            SettingsValueType::Color => Value::String("#007acc".to_string()),
            SettingsValueType::String => Value::String(String::new()),
        });
        let title = key
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(key)
            .to_string();
        let description = prop
            .get("description")
            .or_else(|| prop.get("markdownDescription"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let markdown_description = prop
            .get("markdownDescription")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let enum_descriptions = prop
            .get("enumDescriptions")
            .or_else(|| prop.get("markdownEnumDescriptions"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|v| v.as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        let deprecation_message = prop
            .get("markdownDeprecationMessage")
            .or_else(|| prop.get("deprecationMessage"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);
        let mut tags: Vec<String> = prop
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if deprecation_message.is_some()
            && !tags.iter().any(|t| t.eq_ignore_ascii_case("deprecated"))
        {
            tags.push("deprecated".to_string());
        }
        let restricted = prop
            .get("restricted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let minimum = prop.get("minimum").and_then(Value::as_f64);
        let maximum = prop.get("maximum").and_then(Value::as_f64);
        let category_name = if category.trim().is_empty() {
            "Extensions"
        } else {
            category.trim()
        };
        let mut item = Self::new(key, category_name, &title, &description, value_type, default);
        item.markdown_description = markdown_description;
        item.enum_descriptions = enum_descriptions;
        item.deprecation_message = deprecation_message;
        item.tags = tags;
        item.restricted = restricted;
        item.minimum = minimum;
        item.maximum = maximum;
        item.is_integer = is_integer;
        item
    }

    /// Build a [`SettingsItem`] directly from a platform [`SettingSchema`].
    pub fn from_setting_schema(category: &str, schema: &SettingSchema) -> Self {
        let value_type = if let Some(vals) = &schema.enum_values {
            let opts: Vec<String> = vals
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            if opts.is_empty() {
                SettingsValueType::String
            } else {
                SettingsValueType::Enum(opts)
            }
        } else {
            match &schema.value_type {
                SettingType::Boolean => SettingsValueType::Bool,
                SettingType::Number | SettingType::Integer => SettingsValueType::Number,
                SettingType::Array => SettingsValueType::Array,
                SettingType::Object => SettingsValueType::Object,
                _ => SettingsValueType::String,
            }
        };
        let default = schema.default.clone().unwrap_or_else(|| match &value_type {
            SettingsValueType::Bool => Value::Bool(false),
            SettingsValueType::Number => Value::from(0),
            SettingsValueType::Enum(o) => Value::String(o.first().cloned().unwrap_or_default()),
            SettingsValueType::Object => serde_json::json!({}),
            SettingsValueType::Array => serde_json::json!([]),
            SettingsValueType::Color => Value::String("#007acc".to_string()),
            SettingsValueType::String => Value::String(String::new()),
        });
        let title = schema
            .key
            .rsplit('.')
            .next()
            .unwrap_or(&schema.key)
            .to_string();
        let desc = schema.description.as_deref().unwrap_or("");
        let mut item = Self::new(&schema.key, category, &title, desc, value_type, default);
        item.deprecation_message = schema
            .markdown_deprecation_message
            .clone()
            .or_else(|| schema.deprecation_message.clone());
        if item.deprecation_message.is_some() {
            item.tags.push("deprecated".to_string());
        }
        item.restricted = schema.restricted;
        item.minimum = schema.minimum;
        item.maximum = schema.maximum;
        item.is_integer = schema.value_type == SettingType::Integer;
        item
    }

    /// Extract all [`SettingsItem`] entries from a VS Code `contributes.configuration` JSON value
    /// (supporting both a single schema object and an array of schema objects).
    pub fn from_configuration_schema(fallback_category: &str, schema: &Value) -> Vec<Self> {
        Self::from_configuration_schema_for_extension(None, fallback_category, schema)
    }

    /// Extract [`SettingsItem`] entries from a VS Code `contributes.configuration` JSON value,
    /// attaching `extension_id` (e.g. `"rust-lang.rust-analyzer"`) for `@ext:` search filtering.
    pub fn from_configuration_schema_for_extension(
        extension_id: Option<&str>,
        fallback_category: &str,
        schema: &Value,
    ) -> Vec<Self> {
        let mut out = Vec::new();
        let schemas: Vec<&Value> = match schema {
            Value::Array(arr) => arr.iter().collect(),
            obj @ Value::Object(_) => vec![obj],
            _ => Vec::new(),
        };
        for s in schemas {
            let title = s
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or(fallback_category);
            if let Some(props) = s.get("properties").and_then(|v| v.as_object()) {
                for (key, prop_val) in props {
                    let mut item = Self::from_contributed_property(title, key, prop_val);
                    item.extension_id = extension_id.map(ToString::to_string);
                    out.push(item);
                }
            }
        }
        out
    }

    fn new(
        key: &str,
        category: &str,
        title: &str,
        description: &str,
        vtype: SettingsValueType,
        default: Value,
    ) -> Self {
        Self {
            key: key.to_owned(),
            category: category.to_owned(),
            title: title.to_owned(),
            description: description.to_owned(),
            value_type: vtype,
            current_value: default.clone(),
            default_value: default,
            markdown_description: None,
            enum_descriptions: Vec::new(),
            deprecation_message: None,
            extension_id: None,
            tags: Vec::new(),
            restricted: false,
            minimum: None,
            maximum: None,
            is_integer: false,
        }
    }

    pub fn is_deprecated(&self) -> bool {
        self.deprecation_message.is_some()
            || self.tags.iter().any(|t| t.eq_ignore_ascii_case("deprecated"))
    }
}

// ── Default schema ───────────────────────────────────────────────────────────

/// Returns the built-in settings schema (≥ 20 well-known VS Code settings).
pub fn default_settings_schema() -> Vec<SettingsItem> {
    vec![
        SettingsItem::new(
            "editor.fontFamily",
            "Editor",
            "Font Family",
            "Controls the font family (comma-separated CSS list).",
            SettingsValueType::String,
            Value::from(rustcode_platform::render::default_monospace_font_family()),
        ),
        SettingsItem::new(
            "editor.fontSize",
            "Editor",
            "Font Size",
            "Controls the font size in pixels.",
            SettingsValueType::Number,
            Value::from(14),
        ),
        SettingsItem::new(
            "editor.lineHeight",
            "Editor",
            "Line Height",
            "Controls the line height. 0 uses auto (1.35x, 1.5x on macOS); < 8 is a multiplier.",
            SettingsValueType::Number,
            Value::from(0),
        ),
        SettingsItem::new(
            "editor.fontWeight",
            "Editor",
            "Font Weight",
            "Controls the font weight (normal, bold, or 100..1000).",
            SettingsValueType::String,
            Value::from("normal"),
        ),
        SettingsItem::new(
            "editor.letterSpacing",
            "Editor",
            "Letter Spacing",
            "Controls the letter spacing in pixels.",
            SettingsValueType::Number,
            Value::from(0),
        ),
        SettingsItem::new(
            "editor.fontLigatures",
            "Editor",
            "Font Ligatures",
            "Enables/disables font ligatures or specifies OpenType feature settings.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "editor.tabSize",
            "Editor",
            "Tab Size",
            "The number of spaces a tab is equal to.",
            SettingsValueType::Number,
            Value::from(4),
        ),
        SettingsItem::new(
            "editor.wordWrap",
            "Editor",
            "Word Wrap",
            "Controls how lines should wrap.",
            SettingsValueType::Enum(vec![
                "off".into(),
                "on".into(),
                "wordWrapColumn".into(),
                "bounded".into(),
            ]),
            Value::from("off"),
        ),
        SettingsItem::new(
            "editor.wordWrapColumn",
            "Editor",
            "Word Wrap Column",
            "Controls the wrapping column of the editor when word wrap is set to wordWrapColumn or bounded.",
            SettingsValueType::Number,
            Value::from(80),
        ),
        SettingsItem::new(
            "editor.minimap.enabled",
            "Editor",
            "Minimap: Enabled",
            "Controls whether the minimap is shown.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "editor.lineNumbers",
            "Editor",
            "Line Numbers",
            "Controls the display of line numbers.",
            SettingsValueType::Enum(vec![
                "off".into(),
                "on".into(),
                "relative".into(),
                "interval".into(),
            ]),
            Value::from("on"),
        ),
        SettingsItem::new(
            "editor.formatOnSave",
            "Editor",
            "Format On Save",
            "Format a file on save.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "editor.formatOnPaste",
            "Editor",
            "Format On Paste",
            "Controls whether the editor should automatically format pasted content.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "editor.autoSave",
            "Editor",
            "Auto Save",
            "Controls auto save of editors that have unsaved changes.",
            SettingsValueType::Enum(vec![
                "off".into(),
                "afterDelay".into(),
                "onFocusChange".into(),
                "onWindowChange".into(),
            ]),
            Value::from("off"),
        ),
        SettingsItem::new(
            "editor.cursorStyle",
            "Editor",
            "Cursor Style",
            "Controls the cursor style.",
            SettingsValueType::Enum(vec![
                "block".into(),
                "underline".into(),
                "line".into(),
                "block-outline".into(),
                "underline-thin".into(),
                "line-thin".into(),
            ]),
            Value::from("line"),
        ),
        SettingsItem::new(
            "editor.renderWhitespace",
            "Editor",
            "Render Whitespace",
            "Controls how the editor should render whitespace characters.",
            SettingsValueType::Enum(vec![
                "none".into(),
                "boundary".into(),
                "selection".into(),
                "trailing".into(),
                "all".into(),
            ]),
            Value::from("selection"),
        ),
        SettingsItem::new(
            "editor.showFoldingControls",
            "Editor",
            "Show Folding Controls",
            "Controls when the folding controls on the gutter are shown.",
            SettingsValueType::Enum(vec!["always".into(), "never".into(), "mouseover".into()]),
            Value::from("mouseover"),
        ),
        SettingsItem::new(
            "workbench.colorTheme",
            "Workbench",
            "Color Theme",
            "Specifies the color theme used in the workbench.",
            SettingsValueType::String,
            Value::from("Dark 2026"),
        ),
        SettingsItem::new(
            "workbench.iconTheme",
            "Workbench",
            "Icon Theme",
            "Specifies the file icon theme used in the workbench.",
            SettingsValueType::String,
            Value::from("vs-seti"),
        ),
        SettingsItem::new(
            "workbench.editor.enablePreview",
            "Workbench",
            "Enable Preview Editors",
            "Show a file opened with a single click in a tab that the next one reuses.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "workbench.sideBar.location",
            "Workbench",
            "Sidebar Location",
            "Controls the location of the primary side bar.",
            SettingsValueType::Enum(vec!["left".into(), "right".into()]),
            Value::from("left"),
        ),
        SettingsItem::new(
            "workbench.experimental.modernUI",
            "Workbench",
            "Experimental: Modern UI",
            "Controls whether the side bars, editor area and panel are shown as floating cards with rounded corners and gaps, with a refreshed set of workbench styles.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "workbench.experimental.modernUIUppercaseViewHeaders",
            "Workbench",
            "Experimental: Modern UI Uppercase View Headers",
            "Controls whether view headers use uppercase text when the Modern UI is enabled.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "workbench.experimental.modernUIEditorTabStyle",
            "Workbench",
            "Experimental: Modern UI Editor Tab Style",
            "Controls whether tabs are connected to the editor or shown as separate rounded pills when the Modern UI is enabled.",
            SettingsValueType::Enum(vec!["connected".into(), "pill".into()]),
            Value::from("connected"),
        ),
        SettingsItem::new(
            "window.density.layout",
            "Window",
            "Density: Layout",
            "Controls the spacing between workbench parts when the Modern UI is enabled. Compact removes the gaps.",
            SettingsValueType::Enum(vec!["default".into(), "compact".into()]),
            Value::from("default"),
        ),
        SettingsItem::new(
            "workbench.statusBar.visible",
            "Workbench",
            "Status Bar: Visible",
            "Controls the visibility of the status bar at the bottom of the workbench.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "files.autoSave",
            "Files",
            "Auto Save",
            "Controls auto-save of dirty editors.",
            SettingsValueType::Enum(vec![
                "off".into(),
                "afterDelay".into(),
                "onFocusChange".into(),
                "onWindowChange".into(),
            ]),
            Value::from("off"),
        ),
        SettingsItem::new(
            "files.encoding",
            "Files",
            "Encoding",
            "The default character set encoding to use when reading and writing files.",
            SettingsValueType::String,
            Value::from("utf8"),
        ),
        SettingsItem::new(
            "files.eol",
            "Files",
            "EOL",
            "The default end of line character.",
            SettingsValueType::Enum(vec!["\n".into(), "\r\n".into(), "auto".into()]),
            Value::from("auto"),
        ),
        SettingsItem::new(
            "terminal.integrated.fontFamily",
            "Terminal",
            "Font Family",
            "Controls the font family of the terminal (inherits editor.fontFamily when empty).",
            SettingsValueType::String,
            Value::from(""),
        ),
        SettingsItem::new(
            "terminal.integrated.fontSize",
            "Terminal",
            "Font Size",
            "Controls the font size in pixels of the terminal.",
            SettingsValueType::Number,
            Value::from(14),
        ),
        SettingsItem::new(
            "terminal.integrated.fontWeight",
            "Terminal",
            "Font Weight",
            "Controls the font weight of the terminal (normal, bold, or 100..1000).",
            SettingsValueType::String,
            Value::from("normal"),
        ),
        SettingsItem::new(
            "terminal.integrated.lineHeight",
            "Terminal",
            "Line Height",
            "Controls the line height of the terminal.",
            SettingsValueType::Number,
            Value::from(0),
        ),
        SettingsItem::new(
            "terminal.integrated.letterSpacing",
            "Terminal",
            "Letter Spacing",
            "Controls the letter spacing in pixels of the terminal.",
            SettingsValueType::Number,
            Value::from(0),
        ),
        #[cfg(not(windows))]
        SettingsItem::new(
            "terminal.integrated.shell.linux",
            "Terminal",
            "Shell: Linux",
            "The path of the shell that the terminal uses on Linux.",
            SettingsValueType::String,
            Value::from(""),
        ),
        #[cfg(windows)]
        SettingsItem::new(
            "terminal.integrated.shell.windows",
            "Terminal",
            "Shell: Windows",
            "The path of the shell that the terminal uses on Windows.",
            SettingsValueType::String,
            Value::from(""),
        ),
        SettingsItem::new(
            "git.enableSmartCommit",
            "Git",
            "Enable Smart Commit",
            "Commit all changes when there are no staged changes.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "extensions.autoUpdate",
            "Extensions",
            "Auto Update",
            "Controls the automatic update behavior of extensions.",
            SettingsValueType::Enum(vec!["true".into(), "onlyEnabledExtensions".into(), "false".into()]),
            Value::from("true"),
        ),
        SettingsItem::new(
            "window.zoomLevel",
            "Window",
            "Zoom Level",
            "Adjust the zoom level of the window. Positive values zoom in, negative values zoom out.",
            SettingsValueType::Number,
            Value::from(0),
        ),
        SettingsItem::new(
            "breadcrumbs.enabled",
            "Breadcrumbs",
            "Enabled",
            "Enable/disable navigation breadcrumbs.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "search.exclude",
            "Search",
            "Exclude",
            "Configure glob patterns for excluding files and folders in searches.",
            SettingsValueType::Object,
            serde_json::json!({
                "**/node_modules": true,
                "**/bower_components": true,
                "**/*.code-search": true
            }),
        ),
        // Phase 11 M3: accessibility & high contrast
        SettingsItem::new(
            "editor.accessibilitySupport",
            "Editor",
            "Accessibility Support",
            "Controls whether the editor runs in screen reader accessibility mode.",
            SettingsValueType::Enum(vec!["auto".into(), "on".into(), "off".into()]),
            Value::from("auto"),
        ),
        SettingsItem::new(
            "window.autoDetectHighContrast",
            "Window",
            "Auto Detect High Contrast",
            "Controls whether high contrast theme is automatically activated based on the OS.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "workbench.preferredHighContrastColorTheme",
            "Workbench",
            "Preferred High Contrast Color Theme",
            "Specifies the color theme used in high contrast mode.",
            SettingsValueType::String,
            Value::from("Default High Contrast"),
        ),
        SettingsItem::new(
            "workbench.preferredHighContrastLightColorTheme",
            "Workbench",
            "Preferred High Contrast Light Color Theme",
            "Specifies the color theme used in light high contrast mode.",
            SettingsValueType::String,
            Value::from("Default High Contrast Light"),
        ),
        SettingsItem::new(
            "window.titleBarStyle",
            "Window",
            "Title Bar Style",
            "Adjust the appearance of window title bars.",
            SettingsValueType::Enum(vec!["native".into(), "custom".into()]),
            Value::from("custom"),
        ),
        SettingsItem::new(
            "window.title",
            "Window",
            "Title",
            "Controls the window title based on the current active editor.",
            SettingsValueType::String,
            Value::from("${activeEditorShort}${separator}${rootName}"),
        ),
        SettingsItem::new(
            "window.titleSeparator",
            "Window",
            "Title Separator",
            "Separator used by window.title.",
            SettingsValueType::String,
            Value::from(" - "),
        ),
        SettingsItem::new(
            "window.restoreWindows",
            "Window",
            "Restore Windows",
            "Controls how windows are being reopened after starting up.",
            SettingsValueType::Enum(vec![
                "preserve".into(),
                "all".into(),
                "folders".into(),
                "one".into(),
                "none".into(),
            ]),
            Value::from("all"),
        ),
        SettingsItem::new(
            "window.autoDetectColorScheme",
            "Window",
            "Auto Detect Color Scheme",
            "If enabled, automatically switches between preferred light and dark color themes based on the OS.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "workbench.preferredDarkColorTheme",
            "Workbench",
            "Preferred Dark Color Theme",
            "Specifies the color theme used when OS dark appearance is active.",
            SettingsValueType::String,
            Value::from("Dark 2026"),
        ),
        SettingsItem::new(
            "workbench.preferredLightColorTheme",
            "Workbench",
            "Preferred Light Color Theme",
            "Specifies the color theme used when OS light appearance is active.",
            SettingsValueType::String,
            Value::from("Light 2026"),
        ),
        SettingsItem::new(
            "workbench.startupEditor",
            "Workbench",
            "Startup Editor",
            "Which editor is shown at startup when nothing is opened.",
            SettingsValueType::Enum(vec!["welcomePage".into(), "none".into()]),
            Value::from("welcomePage"),
        ),
        SettingsItem::new(
            "workbench.colorCustomizations",
            "Workbench",
            "Color Customizations",
            "Overrides colours of the current color theme; \"[Theme Name]\" blocks apply to one theme.",
            SettingsValueType::Object,
            serde_json::json!({}),
        ),
        SettingsItem::new(
            "editor.cursorBlinking",
            "Editor",
            "Cursor Blinking",
            "Controls the cursor animation style.",
            SettingsValueType::Enum(vec!["blink".into(), "solid".into()]),
            Value::from("blink"),
        ),
        SettingsItem::new(
            "files.hotExit",
            "Files",
            "Hot Exit",
            "Whether unsaved files are remembered between sessions.",
            SettingsValueType::Enum(vec![
                "off".into(),
                "onExit".into(),
                "onExitAndWindowClose".into(),
            ]),
            Value::from("onExit"),
        ),
        SettingsItem::new(
            "editor.insertSpaces",
            "Editor",
            "Insert Spaces",
            "Insert spaces when pressing Tab. This setting is overridden based on the file contents when editor.detectIndentation is on.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "editor.multiCursorModifier",
            "Editor",
            "Multi Cursor Modifier",
            "The modifier to be used to add multiple cursors with the mouse. The Go to Definition and Open Link mouse gestures adapt so they do not conflict with it.",
            SettingsValueType::Enum(vec!["ctrlCmd".into(), "alt".into()]),
            Value::from("alt"),
        ),
        SettingsItem::new(
            "editor.columnSelection",
            "Editor",
            "Column Selection",
            "Enable that the selection with the mouse and keys is doing column selection.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "files.exclude",
            "Files",
            "Exclude",
            "Configure glob patterns for excluding files and folders. The Explorer decides which files and folders to show or hide based on this setting.",
            SettingsValueType::Object,
            serde_json::json!({
                "**/.git": true,
                "**/.svn": true,
                "**/.hg": true,
                "**/.jj": true,
                "**/.DS_Store": true,
                "**/Thumbs.db": true
            }),
        ),
        SettingsItem::new(
            "files.associations",
            "Files",
            "Associations",
            "Configure glob patterns of file associations to languages (for example \"*.extension\": \"html\").",
            SettingsValueType::Object,
            serde_json::json!({}),
        ),
        SettingsItem::new(
            "workbench.editor.labelFormat",
            "Workbench",
            "Label Format",
            "Controls the format of the label for an editor.",
            SettingsValueType::Enum(vec![
                "default".into(),
                "short".into(),
                "medium".into(),
                "long".into(),
            ]),
            Value::from("default"),
        ),
        SettingsItem::new(
            "workbench.editor.wrapTabs",
            "Workbench",
            "Wrap Tabs",
            "Controls whether tabs should be wrapped over multiple lines when exceeding available space.",
            SettingsValueType::Bool,
            Value::from(false),
        ),
        SettingsItem::new(
            "workbench.activityBar.location",
            "Workbench",
            "Activity Bar: Location",
            "Controls the location of the Activity Bar.",
            SettingsValueType::Enum(vec![
                "default".into(),
                "top".into(),
                "bottom".into(),
                "hidden".into(),
            ]),
            Value::from("default"),
        ),
        SettingsItem::new(
            "zenMode.fullScreen",
            "Zen Mode",
            "Full Screen",
            "Controls whether turning on Zen Mode also puts the workbench into full screen mode.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "explorer.sortOrder",
            "Explorer",
            "Sort Order",
            "Controls the property-based sorting of files and folders in the Explorer.",
            SettingsValueType::Enum(vec![
                "default".into(),
                "mixed".into(),
                "filesFirst".into(),
                "type".into(),
                "modified".into(),
                "foldersNestsFiles".into(),
            ]),
            Value::from("default"),
        ),
        SettingsItem::new(
            "explorer.autoReveal",
            "Explorer",
            "Auto Reveal",
            "Controls whether the Explorer should automatically reveal and select files when opening them.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "explorer.compactFolders",
            "Explorer",
            "Compact Folders",
            "Controls whether the Explorer should render folders in a compact form.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "search.useIgnoreFiles",
            "Search",
            "Use Ignore Files",
            "Controls whether to use .gitignore and .ignore files when searching for files.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "http.proxy",
            "HTTP",
            "Proxy",
            "The proxy setting to use. If not set, will be inherited from the http_proxy and https_proxy environment variables.",
            SettingsValueType::String,
            Value::from(""),
        ),
        SettingsItem::new(
            "http.proxyStrictSSL",
            "HTTP",
            "Proxy Strict SSL",
            "Controls whether the proxy server certificate should be verified against the list of supplied CAs.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "update.mode",
            "Update",
            "Mode",
            "Configure whether you receive automatic updates.",
            SettingsValueType::Enum(vec![
                "none".into(),
                "manual".into(),
                "start".into(),
                "default".into(),
            ]),
            Value::from("default"),
        ),
        SettingsItem::new(
            "security.workspace.trust.enabled",
            "Security",
            "Trust: Enabled",
            "Controls whether or not Workspace Trust is enabled.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
        SettingsItem::new(
            "security.workspace.trust.startupPrompt",
            "Security",
            "Trust: Startup Prompt",
            "Controls when the startup prompt to trust a workspace is shown.",
            SettingsValueType::Enum(vec!["always".into(), "once".into(), "never".into()]),
            Value::from("once"),
        ),
        SettingsItem::new(
            "security.workspace.trust.banner",
            "Security",
            "Trust: Banner",
            "Controls when the restricted mode banner is shown.",
            SettingsValueType::Enum(vec![
                "always".into(),
                "untilDismissed".into(),
                "never".into(),
            ]),
            Value::from("untilDismissed"),
        ),
        SettingsItem::new(
            "security.workspace.trust.untrustedFiles",
            "Security",
            "Trust: Untrusted Files",
            "Controls how to handle opening untrusted files in a trusted workspace.",
            SettingsValueType::Enum(vec!["prompt".into(), "open".into(), "newWindow".into()]),
            Value::from("prompt"),
        ),
        SettingsItem::new(
            "security.workspace.trust.emptyWindow",
            "Security",
            "Trust: Empty Window",
            "Controls whether or not the empty window is trusted by default.",
            SettingsValueType::Bool,
            Value::from(true),
        ),
    ]
}

/// Returns the default category tree for the settings sidebar: VS Code's table of contents
/// (`settingsLayout.ts`). Groups with no settings are left out when it is drawn.
pub fn default_categories() -> Vec<SettingsCategory> {
    let leaves = |items: &[(&str, &str)]| -> Vec<SettingsCategory> {
        items
            .iter()
            .map(|(id, label)| SettingsCategory::leaf(id, label))
            .collect()
    };
    vec![
        SettingsCategory::leaf("commonlyUsed", "Commonly Used"),
        SettingsCategory::group(
            "editor",
            "Text Editor",
            leaves(&[
                ("editor.cursor", "Cursor"),
                ("editor.find", "Find"),
                ("editor.font", "Font"),
                ("editor.formatting", "Formatting"),
                ("editor.diffEditor", "Diff Editor"),
                ("editor.minimap", "Minimap"),
                ("editor.suggestions", "Suggestions"),
                ("editor.files", "Files"),
            ]),
        ),
        SettingsCategory::group(
            "workbench",
            "Workbench",
            leaves(&[
                ("workbench.appearance", "Appearance"),
                ("workbench.breadcrumbs", "Breadcrumbs"),
                ("workbench.editor", "Editor Management"),
                ("workbench.settings", "Settings Editor"),
                ("workbench.zenMode", "Zen Mode"),
                ("workbench.screencastMode", "Screencast Mode"),
            ]),
        ),
        SettingsCategory::group(
            "window",
            "Window",
            leaves(&[("window.newWindow", "New Window")]),
        ),
        SettingsCategory::group(
            "features",
            "Features",
            leaves(&[
                ("features.accessibilitySignals", "Accessibility Signals"),
                ("features.accessibility", "Accessibility"),
                ("features.explorer", "Explorer"),
                ("features.search", "Search"),
                ("features.debug", "Debug"),
                ("features.testing", "Testing"),
                ("features.scm", "Source Control"),
                ("features.extensions", "Extensions"),
                ("features.terminal", "Terminal"),
                ("features.task", "Task"),
                ("features.problems", "Problems"),
                ("features.output", "Output"),
                ("features.comments", "Comments"),
                ("features.remote", "Remote"),
                ("features.timeline", "Timeline"),
                ("features.notebook", "Notebook"),
                ("features.mergeEditor", "Merge Editor"),
                ("features.chat", "Chat"),
            ]),
        ),
        SettingsCategory::group(
            "application",
            "Application",
            leaves(&[
                ("application.http", "HTTP"),
                ("application.keyboard", "Keyboard"),
                ("application.update", "Update"),
                ("application.telemetry", "Telemetry"),
                ("application.settingsSync", "Settings Sync"),
                ("application.other", "Other"),
            ]),
        ),
        SettingsCategory::group(
            "security",
            "Security",
            leaves(&[("security.workspace", "Workspace")]),
        ),
        // Settings of extensions, one child per extension; Git is built in.
        SettingsCategory::group("extensions", "Extensions", leaves(&[("ext:git", "Git")])),
    ]
}

/// The settings VS Code lists under Commonly Used.
const COMMONLY_USED: [&str; 12] = [
    "files.autoSave",
    "editor.fontSize",
    "editor.fontFamily",
    "editor.tabSize",
    "editor.renderWhitespace",
    "editor.cursorStyle",
    "editor.multiCursorModifier",
    "editor.insertSpaces",
    "editor.wordWrap",
    "files.exclude",
    "files.associations",
    "workbench.editor.enablePreview",
];

/// The setting patterns of each table-of-contents entry, in VS Code's order. A setting
/// belongs to the first child of a group that matches it, otherwise to the group itself.
const TOC_PATTERNS: &[(&str, &[&str])] = &[
    ("editor.cursor", &["editor.cursor*"]),
    ("editor.find", &["editor.find.*"]),
    ("editor.font", &["editor.font*"]),
    ("editor.formatting", &["editor.format*"]),
    ("editor.diffEditor", &["diffEditor.*"]),
    ("editor.minimap", &["editor.minimap.*"]),
    ("editor.suggestions", &["editor.*suggest*"]),
    ("editor.files", &["files.*"]),
    ("editor", &["editor.*"]),
    (
        "workbench.appearance",
        &[
            "workbench.activityBar.*",
            "workbench.*color*",
            "workbench.fontAliasing",
            "workbench.iconTheme",
            "workbench.sidebar.location",
            "workbench.*.visible",
            "workbench.tips.enabled",
            "workbench.tree.*",
            "workbench.view.*",
        ],
    ),
    ("workbench.breadcrumbs", &["breadcrumbs.*"]),
    ("workbench.editor", &["workbench.editor.*"]),
    ("workbench.settings", &["workbench.settings.*"]),
    ("workbench.zenMode", &["zenMode.*"]),
    ("workbench.screencastMode", &["screencastMode.*"]),
    ("workbench", &["workbench.*"]),
    ("window.newWindow", &["window.*newwindow*"]),
    ("window", &["window.*"]),
    ("features.accessibilitySignals", &["accessibility.signal*"]),
    ("features.accessibility", &["accessibility.*"]),
    ("features.explorer", &["explorer.*", "outline.*"]),
    ("features.search", &["search.*"]),
    ("features.debug", &["debug.*", "launch"]),
    ("features.testing", &["testing.*"]),
    ("features.scm", &["scm.*"]),
    ("features.extensions", &["extensions.*"]),
    ("features.terminal", &["terminal.*"]),
    ("features.task", &["task.*"]),
    ("features.problems", &["problems.*"]),
    ("features.output", &["output.*"]),
    ("features.comments", &["comments.*"]),
    ("features.remote", &["remote.*"]),
    ("features.timeline", &["timeline.*"]),
    ("features.notebook", &["notebook.*", "interactiveWindow.*"]),
    ("features.mergeEditor", &["mergeEditor.*"]),
    ("features.chat", &["chat.*", "inlineChat.*"]),
    ("application.http", &["http.*"]),
    ("application.keyboard", &["keyboard.*"]),
    ("application.update", &["update.*"]),
    ("application.telemetry", &["telemetry.*"]),
    ("application.settingsSync", &["settingsSync.*"]),
    ("application.other", &["application.*"]),
    ("security.workspace", &["security.workspace.*"]),
    ("security", &["security.*"]),
];

/// Case-insensitive match of a setting key against a VS Code TOC pattern, where `*` stands
/// for any run of characters.
fn toc_pattern_matches(pattern: &str, key: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let key = key.to_ascii_lowercase();
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = key.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The table-of-contents entry a core setting belongs to, or `None` when no core entry
/// lists it (it then goes under Extensions).
pub fn toc_entry_for_key(key: &str) -> Option<&'static str> {
    TOC_PATTERNS
        .iter()
        .find(|(_, patterns)| patterns.iter().any(|p| toc_pattern_matches(p, key)))
        .map(|(id, _)| *id)
}

// ── Action ───────────────────────────────────────────────────────────────────

/// Actions dispatched to the settings UI.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsUiAction {
    Open,
    Close,
    Search(String),
    SelectCategory(String),
    ToggleBool(String, bool),
    SetString(String, String),
    SetNumber(String, f64),
    SetObject(String, Value),
    SetArray(String, Vec<String>),
    SetScope(SettingsScope),
    SetLanguageOverride(Option<String>),
    OpenSettingsJson,
    ResetToDefault(String),
}

/// Active keyboard focus inside the Settings UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsFocus {
    Search,
    ItemInput(String),
    ArrayItem { key: String, index: Option<usize> },
    ObjectAddKey(String),
    ObjectAddValue(String),
    ObjectEntryValue { key: String, entry_key: String },
    None,
}

/// Hit-test regions recorded during `View::render`.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsHitTarget {
    SearchBar(Rect),
    ScopeTab { scope: SettingsScope, rect: Rect },
    OpenSettingsJson(Rect),
    Category { id: String, rect: Rect },
    ToggleBool { key: String, rect: Rect },
    EnumOption { key: String, value: String, rect: Rect },
    TextInput { key: String, rect: Rect },
    ArrayAddButton { key: String, rect: Rect },
    ArrayItemInput { key: String, index: usize, rect: Rect },
    ArrayMoveUp { key: String, index: usize, rect: Rect },
    ArrayMoveDown { key: String, index: usize, rect: Rect },
    ArrayRemove { key: String, index: usize, rect: Rect },
    ObjectToggleTable { key: String, rect: Rect },
    ObjectAddEntry { key: String, rect: Rect },
    ObjectRemoveEntry { key: String, entry_key: String, rect: Rect },
    ObjectEntryValueInput { key: String, entry_key: String, rect: Rect },
    /// The dropdown box of an enum setting (opens its option list).
    EnumDropdown { key: String, rect: Rect },
    /// The gear ("More Actions...") button of a setting row.
    ItemGear { key: String, rect: Rect },
    /// An entry of a setting's gear menu.
    GearMenuItem { key: String, command: SettingsGearCommand, rect: Rect },
}

/// Entries of a setting's gear menu, as in VS Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsGearCommand {
    ResetSetting,
    CopySettingId,
    CopySettingAsJson,
}

impl SettingsGearCommand {
    pub fn label(self) -> &'static str {
        match self {
            Self::ResetSetting => "Reset Setting",
            Self::CopySettingId => "Copy Setting ID",
            Self::CopySettingAsJson => "Copy Setting as JSON",
        }
    }
}

/// VS Code's setting title: the key's sections as a `Editor › Minimap: ` prefix and the last
/// one as the label (`fontSize` -> `Font Size`).
pub fn setting_display_title(key: &str, title: &str) -> (String, String) {
    let parts: Vec<&str> = key.split('.').filter(|p| !p.is_empty()).collect();
    let prefix = if parts.len() > 1 {
        let cats: Vec<String> = parts[..parts.len() - 1].iter().map(|p| wordify(p)).collect();
        format!("{}: ", cats.join(" › "))
    } else {
        String::new()
    };
    let label_src = if title.trim().is_empty() {
        parts.last().copied().unwrap_or(key)
    } else {
        title
    };
    (prefix, wordify(label_src))
}

/// `fontSize` -> `Font Size`; text that already has spaces keeps its words, capitalised.
fn wordify(s: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for chunk in s.split([' ', '_']) {
        let mut cur = String::new();
        let mut prev_lower = false;
        for ch in chunk.chars() {
            if ch.is_uppercase() && prev_lower && !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
            cur.push(ch);
        }
        if !cur.is_empty() {
            words.push(cur);
        }
    }
    words
        .into_iter()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ── State ────────────────────────────────────────────────────────────────────

/// Full UI state for the visual settings editor.
pub struct SettingsUiState {
    pub search_query: String,
    pub selected_category: String,
    pub categories: Vec<SettingsCategory>,
    pub all_items: Vec<SettingsItem>,
    /// Indices into `all_items` that pass the current filter.
    pub filtered_items: Vec<usize>,
    pub is_open: bool,
    /// Pending user edits not yet synced to `ConfigurationService` (key → value).
    pub pending_writes: HashMap<String, Value>,
    /// Pending user edits and resets not yet flushed to `settings.json` on disk
    /// (`Some(v)` = set/update key, `None` = remove/reset key).
    pub pending_disk_writes: HashMap<String, Option<Value>>,
}

impl Default for SettingsUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsUiState {
    pub fn new() -> Self {
        let all_items = default_settings_schema();
        let filtered: Vec<usize> = (0..all_items.len()).collect();
        Self {
            search_query: String::new(),
            selected_category: String::new(),
            categories: default_categories(),
            all_items,
            filtered_items: filtered,
            is_open: false,
            pending_writes: HashMap::new(),
            pending_disk_writes: HashMap::new(),
        }
    }

    pub fn open(&mut self) {
        self.is_open = true;
    }

    /// Register (or update) extension-contributed `contributes.configuration` settings items
    /// so they appear live in the visual Settings UI under `"Extensions"` and their own category.
    pub fn register_extension_settings(&mut self, items: Vec<SettingsItem>) {
        if items.is_empty() {
            return;
        }
        let mut ext_children: Vec<SettingsCategory> = Vec::new();
        for item in items {
            let cat_id = format!("ext:{}", item.category.to_ascii_lowercase());
            if !ext_children.iter().any(|c| c.id == cat_id) {
                ext_children.push(SettingsCategory::leaf(&cat_id, &item.category));
            }
            if let Some(existing) = self.all_items.iter_mut().find(|i| i.key == item.key) {
                let current = existing.current_value.clone();
                *existing = item;
                existing.current_value = current;
            } else {
                self.all_items.push(item);
            }
        }
        if let Some(ext_cat) = self.categories.iter_mut().find(|c| c.id == "extensions") {
            for child in ext_children {
                if !ext_cat.children.iter().any(|c| c.id == child.id) {
                    ext_cat.children.push(child);
                }
            }
        }
        self.apply_filters();
    }

    pub fn close(&mut self) {
        self.is_open = false;
    }

    /// Returns whether `item` belongs to `category_id` (empty / `"all"` matches all items).
    /// A group holds its own settings and those of its children.
    pub fn matches_category(item: &SettingsItem, category_id: &str) -> bool {
        if category_id.is_empty() || category_id.eq_ignore_ascii_case("all") {
            return true;
        }
        if category_id == "commonlyUsed" {
            return COMMONLY_USED.contains(&item.key.as_str());
        }
        // Extension settings go under Extensions, whatever their keys, as in VS Code.
        let core_entry = if item.extension_id.is_some() {
            None
        } else {
            toc_entry_for_key(&item.key)
        };
        if let Some(target) = category_id.strip_prefix("ext:") {
            return core_entry.is_none() && item.category.eq_ignore_ascii_case(target);
        }
        if category_id == "extensions" {
            return core_entry.is_none();
        }
        core_entry.is_some_and(|entry| {
            entry == category_id
                || entry
                    .strip_prefix(category_id)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    /// The table-of-contents entries that hold at least one setting; VS Code leaves the
    /// others out.
    pub fn nonempty_categories(&self) -> HashSet<String> {
        let mut ids = HashSet::new();
        for item in &self.all_items {
            if COMMONLY_USED.contains(&item.key.as_str()) {
                ids.insert("commonlyUsed".to_string());
            }
            let core_entry = if item.extension_id.is_some() {
                None
            } else {
                toc_entry_for_key(&item.key)
            };
            match core_entry {
                Some(entry) => {
                    ids.insert(entry.split('.').next().unwrap_or(entry).to_string());
                    ids.insert(entry.to_string());
                }
                None => {
                    ids.insert("extensions".to_string());
                    ids.insert(format!("ext:{}", item.category.to_ascii_lowercase()));
                }
            }
        }
        ids
    }

    /// The rows of the table of contents as drawn: `(id, label, indent, expanded)`, where
    /// `expanded` is set for groups. A group shows its children while it or one of them is
    /// selected.
    pub fn toc_rows(
        &self,
        nonempty: &HashSet<String>,
    ) -> Vec<(String, String, f32, Option<bool>)> {
        let mut rows = vec![(String::new(), "All Settings".to_string(), 12.0, None)];
        for cat in self.categories.iter().filter(|c| nonempty.contains(&c.id)) {
            let children: Vec<&SettingsCategory> = cat
                .children
                .iter()
                .filter(|c| nonempty.contains(&c.id))
                .collect();
            if children.is_empty() {
                rows.push((cat.id.clone(), cat.label.clone(), 12.0, None));
                continue;
            }
            let expanded = self.selected_category == cat.id
                || children.iter().any(|c| c.id == self.selected_category);
            rows.push((cat.id.clone(), cat.label.clone(), 12.0, Some(expanded)));
            if expanded {
                for child in children {
                    rows.push((child.id.clone(), child.label.clone(), 30.0, None));
                }
            }
        }
        rows
    }

    /// Recomputes `filtered_items` by intersecting `selected_category` and structured VS Code
    /// search filters (`@modified`, `@ext:`, `@id:`, `@lang:`, `@tag:`, `@feature:`).
    pub fn apply_filters(&mut self) {
        let parsed = ParsedSettingsQuery::parse(&self.search_query);
        let cat = self.selected_category.clone();
        self.filtered_items = self
            .all_items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                if !Self::matches_category(item, &cat) {
                    return false;
                }
                if parsed.is_empty() {
                    return true;
                }
                if parsed.modified_only && item.current_value == item.default_value {
                    return false;
                }
                if !parsed.ext_filters.is_empty() {
                    let matched_ext = parsed.ext_filters.iter().any(|ef| {
                        item.extension_id
                            .as_deref()
                            .is_some_and(|eid| eid.to_ascii_lowercase().contains(ef))
                            || item.category.to_ascii_lowercase().contains(ef)
                            || item.key.to_ascii_lowercase().starts_with(ef)
                    });
                    if !matched_ext {
                        return false;
                    }
                }
                if !parsed.id_filters.is_empty() {
                    let key_lower = item.key.to_ascii_lowercase();
                    if !parsed
                        .id_filters
                        .iter()
                        .any(|id_f| key_lower == *id_f || key_lower.starts_with(id_f))
                    {
                        return false;
                    }
                }
                if !parsed.tag_filters.is_empty() {
                    let matched_all_tags = parsed.tag_filters.iter().all(|tf| {
                        if tf == "deprecated" {
                            item.is_deprecated()
                        } else {
                            item.tags.iter().any(|t| t.eq_ignore_ascii_case(tf))
                        }
                    });
                    if !matched_all_tags {
                        return false;
                    }
                }
                if !parsed.feature_filters.is_empty() {
                    let key_lower = item.key.to_ascii_lowercase();
                    let matched_feature = parsed.feature_filters.iter().any(|feat| {
                        let prefixes = feature_prefixes(feat);
                        if prefixes.is_empty() {
                            key_lower.starts_with(&format!("{feat}."))
                                || item.category.eq_ignore_ascii_case(feat)
                        } else {
                            prefixes.iter().any(|p| key_lower.starts_with(p))
                        }
                    });
                    if !matched_feature {
                        return false;
                    }
                }
                if !parsed.free_terms.is_empty() {
                    let key_l = item.key.to_lowercase();
                    let title_l = item.title.to_lowercase();
                    let desc_l = item.description.to_lowercase();
                    let md_l = item
                        .markdown_description
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase();
                    let cat_l = item.category.to_lowercase();
                    let ext_l = item
                        .extension_id
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase();
                    for term in &parsed.free_terms {
                        if !(key_l.contains(term)
                            || title_l.contains(term)
                            || desc_l.contains(term)
                            || md_l.contains(term)
                            || cat_l.contains(term)
                            || ext_l.contains(term))
                        {
                            return false;
                        }
                    }
                }
                true
            })
            .map(|(i, _)| i)
            .collect();
    }

    /// Fuzzy-filter settings by `query` across key, title, and description.
    pub fn apply_search(&mut self, query: &str) {
        self.search_query = query.to_owned();
        self.apply_filters();
    }

    /// Select a category and refresh `filtered_items`.
    pub fn select_category(&mut self, category: &str) {
        self.selected_category = category.to_owned();
        self.apply_filters();
    }

    /// Returns references to the currently visible settings items.
    pub fn get_filtered(&self) -> Vec<&SettingsItem> {
        self.filtered_items.iter().map(|&i| &self.all_items[i]).collect()
    }

    /// Update the current value of a setting (queues both in-memory and disk writes).
    pub fn update_value(&mut self, key: &str, val: Value) {
        if let Some(item) = self.all_items.iter_mut().find(|i| i.key == key) {
            item.current_value = val.clone();
            self.pending_writes.insert(key.to_owned(), val.clone());
            self.pending_disk_writes.insert(key.to_owned(), Some(val));
        }
    }

    /// Reset a setting back to its default value (queues removal on disk).
    pub fn reset_to_default(&mut self, key: &str) {
        if let Some(item) = self.all_items.iter_mut().find(|i| i.key == key) {
            item.current_value = item.default_value.clone();
            self.pending_writes.remove(key);
            self.pending_disk_writes.insert(key.to_owned(), None);
        }
    }
}

// ── View ─────────────────────────────────────────────────────────────────────

/// GPUI-compatible presenter for the settings editor.
pub struct SettingsUiView {
    pub state: SettingsUiState,
    pub config: Option<ConfigurationService>,
    /// Optional user `settings.json` path for comment-preserving disk persistence.
    pub settings_path: Option<PathBuf>,
    /// Optional workspace `.vscode/settings.json` path for Workspace scope persistence.
    pub workspace_settings_path: Option<PathBuf>,
    /// Available multi-root workspace folders `(display_name, path)` for Folder scope tab.
    pub workspace_folders: Vec<(String, PathBuf)>,
    /// Currently selected configuration scope (`User` / `Workspace` / `Folder`).
    pub active_scope: SettingsScope,
    /// Optional active `[language]` override block (e.g. `"rust"` from `@lang:rust`).
    pub active_language_override: Option<String>,
    /// Whether the workspace is currently in Restricted Mode (`!config.is_workspace_trusted()`).
    pub is_restricted_mode: bool,
    /// Pending request triggered by clicking `"Open Settings (JSON)"`.
    pub open_json_requested: Option<SettingsScope>,
    /// Inline validation errors keyed by setting ID (number range/integer/hex/schema).
    pub validation_errors: HashMap<String, String>,
    /// Schema diagnostics returned by `ConfigurationService::validate_value`.
    pub schema_diagnostics: HashMap<String, Vec<SchemaValidationDiagnostic>>,
    /// Keys of Object settings whose interactive key-value table editor is expanded.
    pub expanded_object_tables: HashSet<String>,
    /// Draft key/value buffers for adding a new entry in an expanded Object table.
    pub object_new_key_buffer: String,
    pub object_new_val_buffer: String,
    pub scroll_top: f32,
    pub focus: SettingsFocus,
    pub editing_buffer: String,
    pub last_action: Option<SettingsUiAction>,
    pub hit_targets: RwLock<Vec<SettingsHitTarget>>,
    pub last_content_height: RwLock<f32>,
    last_font: RwLock<FontMetrics>,
    /// The table-of-contents entries with settings, for the item count it was made from.
    toc_nonempty: RwLock<(usize, HashSet<String>)>,
    /// Enum setting whose dropdown list is open.
    pub open_enum_dropdown: Option<String>,
    /// Highlighted option of the open dropdown list (arrow keys / pointer move it, Enter picks).
    pub enum_highlight: Option<usize>,
    /// Setting whose gear menu is open.
    pub open_gear_menu: Option<String>,
    /// Setting row under the pointer: it shows its gear button.
    pub hovered_item: Option<String>,
    /// Setting rows of the last frame, for hover tracking.
    item_rows: RwLock<Vec<(String, Rect)>>,
    /// Text a gear command copied, for the window to put on the clipboard.
    pub pending_clipboard_text: Option<String>,
}

impl Default for SettingsUiView {
    fn default() -> Self {
        Self::new(SettingsUiState::new())
    }
}

impl SettingsUiView {
    pub fn new(state: SettingsUiState) -> Self {
        Self {
            state,
            config: None,
            settings_path: None,
            workspace_settings_path: None,
            workspace_folders: Vec::new(),
            active_scope: SettingsScope::User,
            active_language_override: None,
            is_restricted_mode: false,
            open_json_requested: None,
            validation_errors: HashMap::new(),
            schema_diagnostics: HashMap::new(),
            expanded_object_tables: HashSet::new(),
            object_new_key_buffer: String::new(),
            object_new_val_buffer: String::new(),
            scroll_top: 0.0,
            focus: SettingsFocus::None,
            editing_buffer: String::new(),
            last_action: None,
            hit_targets: RwLock::new(Vec::new()),
            last_content_height: RwLock::new(0.0),
            last_font: RwLock::new(FontMetrics::default_monospace()),
            toc_nonempty: RwLock::new((0, HashSet::new())),
            open_enum_dropdown: None,
            enum_highlight: None,
            open_gear_menu: None,
            hovered_item: None,
            item_rows: RwLock::new(Vec::new()),
            pending_clipboard_text: None,
        }
    }

    /// Options of the enum setting `key` (empty when it is not an enum).
    fn enum_options(&self, key: &str) -> Vec<String> {
        self.state
            .all_items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| match &i.value_type {
                SettingsValueType::Enum(opts) => Some(opts.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Open the dropdown list of the enum setting `key`, highlighting its current value.
    pub fn open_enum_dropdown(&mut self, key: &str) {
        let current = self
            .state
            .all_items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| i.current_value.as_str().map(str::to_string));
        self.enum_highlight = self
            .enum_options(key)
            .iter()
            .position(|o| Some(o.as_str()) == current.as_deref());
        self.open_enum_dropdown = Some(key.to_string());
        self.open_gear_menu = None;
    }

    /// Keys in an open dropdown list: Up/Down/Home/End/PageUp/PageDown move the highlight,
    /// Enter or Space picks it, Escape or Tab closes the list.
    fn handle_enum_dropdown_key(&mut self, code: KeyCode) -> EventResult {
        let Some(key) = self.open_enum_dropdown.clone() else {
            return EventResult::Ignored;
        };
        let opts = self.enum_options(&key);
        let last = opts.len().saturating_sub(1);
        let cur = self.enum_highlight.unwrap_or(0).min(last);
        match code {
            KeyCode::ArrowUp => self.enum_highlight = Some(cur.saturating_sub(1)),
            KeyCode::ArrowDown => self.enum_highlight = Some((cur + 1).min(last)),
            KeyCode::Home | KeyCode::PageUp => self.enum_highlight = Some(0),
            KeyCode::End | KeyCode::PageDown => self.enum_highlight = Some(last),
            KeyCode::Enter | KeyCode::Space => {
                self.open_enum_dropdown = None;
                let picked = self.enum_highlight.and_then(|i| opts.get(i).cloned());
                self.enum_highlight = None;
                if let Some(value) = picked {
                    self.handle_action(SettingsUiAction::SetString(key, value));
                }
            }
            KeyCode::Escape | KeyCode::Tab => {
                self.open_enum_dropdown = None;
                self.enum_highlight = None;
            }
            // Other keys are swallowed while the list is open, as in VS Code.
            _ => {}
        }
        EventResult::Consumed
    }

    /// Run a gear menu command for `key` (Reset Setting, Copy Setting ID, Copy Setting as JSON).
    pub fn run_gear_command(&mut self, key: &str, command: SettingsGearCommand) {
        self.open_gear_menu = None;
        match command {
            SettingsGearCommand::ResetSetting => {
                self.handle_action(SettingsUiAction::ResetToDefault(key.to_string()));
            }
            SettingsGearCommand::CopySettingId => {
                self.pending_clipboard_text = Some(key.to_string());
            }
            SettingsGearCommand::CopySettingAsJson => {
                let value = self
                    .state
                    .all_items
                    .iter()
                    .find(|i| i.key == key)
                    .map(|i| i.current_value.clone())
                    .unwrap_or(Value::Null);
                let mut map = Map::new();
                map.insert(key.to_string(), value);
                self.pending_clipboard_text =
                    serde_json::to_string_pretty(&Value::Object(map)).ok();
            }
        }
    }

    pub fn with_config(mut self, config: ConfigurationService) -> Self {
        self.set_config(config);
        self
    }

    pub fn with_settings_path(mut self, path: PathBuf) -> Self {
        self.settings_path = Some(path);
        self
    }

    pub fn with_workspace_settings_path(mut self, path: PathBuf) -> Self {
        self.workspace_settings_path = Some(path);
        self
    }

    pub fn set_settings_path(&mut self, path: Option<PathBuf>) {
        self.settings_path = path;
    }

    pub fn set_workspace_settings_path(&mut self, path: Option<PathBuf>) {
        self.workspace_settings_path = path;
    }

    pub fn set_workspace_folders(&mut self, folders: Vec<(String, PathBuf)>) {
        self.workspace_folders = folders;
    }

    pub fn set_config(&mut self, config: ConfigurationService) {
        self.sync_from_config(&config);
        self.config = Some(config);
    }

    pub fn take_open_json_request(&mut self) -> Option<SettingsScope> {
        self.open_json_requested.take()
    }

    /// Resolve the active `settings.json` path corresponding to `self.active_scope`.
    pub fn active_scope_settings_path(&self) -> Option<PathBuf> {
        match &self.active_scope {
            SettingsScope::User => self.settings_path.clone(),
            SettingsScope::Workspace => self.workspace_settings_path.clone(),
            SettingsScope::Folder(folder) => {
                if folder.as_os_str().is_empty() {
                    None
                } else {
                    Some(folder.join(".vscode").join("settings.json"))
                }
            }
        }
    }

    /// Switch viewed & edited scope (`User` / `Workspace` / `Folder`) and resync values.
    pub fn set_scope(&mut self, scope: SettingsScope) {
        self.active_scope = scope;
        if let Some(cfg) = self.config.clone() {
            self.sync_from_config(&cfg);
        }
        self.state.apply_filters();
    }

    /// Activate or clear a `[language]` override block (e.g. `Some("rust")`).
    pub fn set_language_override(&mut self, lang: Option<String>) {
        self.active_language_override = lang
            .map(|l| l.trim().trim_matches(|c| c == '[' || c == ']').to_string())
            .filter(|l| !l.is_empty());
        if let Some(cfg) = self.config.clone() {
            self.sync_from_config(&cfg);
        }
        self.state.apply_filters();
    }

    /// Register extension-contributed `contributes.configuration` JSON schemas both in
    /// the Settings UI and (if attached) in `ConfigurationService`.
    pub fn register_extension_configuration_schema(
        &mut self,
        extension_id: Option<&str>,
        fallback_category: &str,
        schema: &Value,
    ) {
        let items = SettingsItem::from_configuration_schema_for_extension(
            extension_id,
            fallback_category,
            schema,
        );
        if let Some(cfg) = &self.config {
            let schemas: Vec<&Value> = match schema {
                Value::Array(arr) => arr.iter().collect(),
                obj @ Value::Object(_) => vec![obj],
                _ => Vec::new(),
            };
            for s in schemas {
                if let Some(props) = s.get("properties").and_then(Value::as_object) {
                    cfg.register_schemas_from_json(props);
                }
            }
        }
        self.state.register_extension_settings(items);
        if let Some(cfg) = self.config.clone() {
            self.sync_from_config(&cfg);
        }
    }

    fn effective_value_from_config(
        scope: &SettingsScope,
        language_override: Option<&str>,
        config: &ConfigurationService,
        item: &SettingsItem,
    ) -> Value {
        let resource = match scope {
            SettingsScope::Folder(f) => Some(f.as_path()),
            _ => None,
        };
        let lang = language_override;
        let insp = config.inspect_for_language(&item.key, resource, lang);

        let scoped_val = if lang.is_some() {
            match scope {
                SettingsScope::User => insp
                    .global_language_value
                    .or(insp.default_language_value)
                    .or(insp.global_value)
                    .or(insp.default_value),
                SettingsScope::Workspace => insp
                    .workspace_language_value
                    .or(insp.global_language_value)
                    .or(insp.default_language_value)
                    .or(insp.workspace_value)
                    .or(insp.global_value)
                    .or(insp.default_value),
                SettingsScope::Folder(_) => insp
                    .workspace_folder_language_value
                    .or(insp.workspace_language_value)
                    .or(insp.global_language_value)
                    .or(insp.default_language_value)
                    .or(insp.workspace_folder_value)
                    .or(insp.workspace_value)
                    .or(insp.global_value)
                    .or(insp.default_value),
            }
        } else {
            match scope {
                SettingsScope::User => config.get_value(&item.key),
                SettingsScope::Workspace => insp
                    .workspace_value
                    .or(insp.global_value)
                    .or(insp.default_value),
                SettingsScope::Folder(_) => insp
                    .workspace_folder_value
                    .or(insp.workspace_value)
                    .or(insp.global_value)
                    .or(insp.default_value),
            }
        };

        scoped_val
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| item.default_value.clone())
    }

    pub fn sync_from_config(&mut self, config: &ConfigurationService) {
        self.is_restricted_mode = !config.is_workspace_trusted();
        self.schema_diagnostics.clear();
        let scope = self.active_scope.clone();
        let lang = self.active_language_override.clone();
        for item in &mut self.state.all_items {
            item.current_value =
                Self::effective_value_from_config(&scope, lang.as_deref(), config, item);
            if config.is_setting_restricted(&item.key) {
                item.restricted = true;
            }
            let diags = config.validate_value(&item.key, &item.current_value);
            if !diags.is_empty() {
                for d in &diags {
                    if d.code == SchemaDiagnosticCode::Deprecated
                        && item.deprecation_message.is_none()
                    {
                        item.deprecation_message = Some(d.message.clone());
                        if !item.tags.iter().any(|t| t.eq_ignore_ascii_case("deprecated")) {
                            item.tags.push("deprecated".to_string());
                        }
                    }
                }
                self.schema_diagnostics.insert(item.key.clone(), diags);
            }
        }
        self.state.pending_writes.clear();
        self.state.pending_disk_writes.clear();
    }

    /// Returns `true` when setting `key` is locked in the current scope due to Restricted Mode.
    pub fn is_item_locked_by_restricted_mode(&self, item: &SettingsItem) -> bool {
        if !self.is_restricted_mode || self.active_scope == SettingsScope::User {
            return false;
        }
        item.restricted
            || self
                .config
                .as_ref()
                .is_some_and(|c| c.is_setting_restricted(&item.key))
    }

    /// Validate a candidate value against item constraints AND `ConfigurationService` schemas.
    pub fn validate_candidate(&self, key: &str, val: &Value) -> Option<String> {
        if let Some(item) = self.state.all_items.iter().find(|i| i.key == key) {
            match &item.value_type {
                SettingsValueType::Number => {
                    let Some(num) = val.as_f64().filter(|n| n.is_finite()) else {
                        return Some("Expected a finite number.".to_string());
                    };
                    if item.is_integer && num.fract() != 0.0 {
                        return Some("Expected an integer value.".to_string());
                    }
                    if let Some(min) = item.minimum {
                        if num < min {
                            return Some(format!("Value must be >= {min}."));
                        }
                    }
                    if let Some(max) = item.maximum {
                        if num > max {
                            return Some(format!("Value must be <= {max}."));
                        }
                    }
                }
                SettingsValueType::Color => {
                    let s = val.as_str().unwrap_or("");
                    if parse_hex_color(s).is_none() {
                        return Some(
                            "Invalid hex color (expected #RGB, #RGBA, #RRGGBB, or #RRGGBBAA)."
                                .to_string(),
                        );
                    }
                }
                _ => {}
            }
        }
        if let Some(cfg) = &self.config {
            let diags = cfg.validate_value(key, val);
            if let Some(err) = diags
                .iter()
                .find(|d| d.severity == ValidationSeverity::Error)
            {
                return Some(err.message.clone());
            }
        }
        None
    }

    /// Returns `true` when there are pending UI changes waiting to be written to `settings.json`.
    pub fn has_pending_writes(&self) -> bool {
        !self.state.pending_writes.is_empty() || !self.state.pending_disk_writes.is_empty()
    }

    /// Drain all pending setting updates (`Some(val)`) and resets (`None`) in deterministic key order.
    pub fn take_pending_disk_writes(&mut self) -> Vec<(String, Option<Value>)> {
        let mut combined = std::mem::take(&mut self.state.pending_disk_writes);
        for (k, v) in std::mem::take(&mut self.state.pending_writes) {
            combined.insert(k, Some(v));
        }
        let mut out: Vec<(String, Option<Value>)> = combined.into_iter().collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Flush all pending UI setting changes to `path` (`settings.json`) using comment-preserving JSONC,
    /// honoring `active_language_override` (`"[lang]"`) when set.
    /// Returns the number of settings written/removed.
    pub fn flush_pending_writes(&mut self, path: &Path) -> Result<usize, String> {
        let updates = self.take_pending_disk_writes();
        if updates.is_empty() {
            return Ok(0);
        }
        if let Some(lang) = self.active_language_override.as_deref() {
            return save_scoped_settings_to_disk(path, Some(lang), &updates);
        }
        let count = updates.len();
        if let Some(cfg) = &self.config {
            cfg.save_settings_batch_to_disk(path, &updates)?;
        } else {
            let tmp_cfg = ConfigurationService::new();
            tmp_cfg.save_settings_batch_to_disk(path, &updates)?;
        }
        Ok(count)
    }

    fn update_and_sync_value(&mut self, key: &str, val: Value) {
        if let Some(item) = self.state.all_items.iter().find(|i| i.key == key) {
            if self.is_item_locked_by_restricted_mode(item) {
                self.validation_errors.insert(
                    key.to_string(),
                    "Setting cannot be modified in Workspace/Folder scope during Restricted Mode."
                        .to_string(),
                );
                return;
            }
        }
        if let Some(err) = self.validate_candidate(key, &val) {
            self.validation_errors.insert(key.to_string(), err);
            return;
        }
        self.validation_errors.remove(key);

        self.state.update_value(key, val.clone());
        let target = self.active_scope.to_configuration_target();
        if let Some(cfg) = &self.config {
            let updated_ok = if let Some(lang) = self.active_language_override.as_deref() {
                update_language_override_in_config(cfg, target, lang, key, Some(val)).is_ok()
            } else {
                cfg.update(key, val, target).is_ok()
            };
            if updated_ok {
                self.state.pending_writes.remove(key);
                if let Some(idx) = self.state.all_items.iter().position(|i| i.key == key) {
                    let eff = Self::effective_value_from_config(
                        &self.active_scope,
                        self.active_language_override.as_deref(),
                        cfg,
                        &self.state.all_items[idx],
                    );
                    self.state.all_items[idx].current_value = eff.clone();
                    let diags = cfg.validate_value(key, &eff);
                    if diags.is_empty() {
                        self.schema_diagnostics.remove(key);
                    } else {
                        self.schema_diagnostics.insert(key.to_string(), diags);
                    }
                }
            }
        }
        if let Some(path) = self.active_scope_settings_path() {
            let _ = self.flush_pending_writes(&path);
        }
    }

    // ── Rich Array & Object-Table interactive editing helpers ────────────────

    pub fn array_add_item(&mut self, key: &str, value: String) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut items = self.current_string_array(key);
        items.push(trimmed.to_string());
        self.handle_action(SettingsUiAction::SetArray(key.to_string(), items));
    }

    pub fn array_edit_item(&mut self, key: &str, index: usize, value: String) {
        let mut items = self.current_string_array(key);
        if index < items.len() {
            items[index] = value;
            self.handle_action(SettingsUiAction::SetArray(key.to_string(), items));
        }
    }

    pub fn array_move_item(&mut self, key: &str, index: usize, up: bool) {
        let mut items = self.current_string_array(key);
        if up && index > 0 && index < items.len() {
            items.swap(index - 1, index);
            self.handle_action(SettingsUiAction::SetArray(key.to_string(), items));
        } else if !up && index + 1 < items.len() {
            items.swap(index, index + 1);
            self.handle_action(SettingsUiAction::SetArray(key.to_string(), items));
        }
    }

    pub fn array_remove_item(&mut self, key: &str, index: usize) {
        let mut items = self.current_string_array(key);
        if index < items.len() {
            items.remove(index);
            self.handle_action(SettingsUiAction::SetArray(key.to_string(), items));
        }
    }

    fn current_string_array(&self, key: &str) -> Vec<String> {
        self.state
            .all_items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| i.current_value.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn toggle_object_table(&mut self, key: &str) {
        if !self.expanded_object_tables.insert(key.to_string()) {
            self.expanded_object_tables.remove(key);
        }
    }

    pub fn object_set_entry(&mut self, key: &str, entry_key: String, entry_val: Value) {
        let trimmed = entry_key.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut map = self
            .state
            .all_items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| i.current_value.as_object())
            .cloned()
            .unwrap_or_else(Map::new);
        map.insert(trimmed.to_string(), entry_val);
        self.handle_action(SettingsUiAction::SetObject(key.to_string(), Value::Object(map)));
    }

    pub fn object_remove_entry(&mut self, key: &str, entry_key: &str) {
        let mut map = self
            .state
            .all_items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| i.current_value.as_object())
            .cloned()
            .unwrap_or_else(Map::new);
        if map.remove(entry_key).is_some() {
            self.handle_action(SettingsUiAction::SetObject(key.to_string(), Value::Object(map)));
        }
    }

    fn compute_total_content_height(&self, bounds: Rect, font: &FontMetrics) -> f32 {
        let (_, list_rect) = compute_list_layout(bounds);
        let list_w = list_rect.width();
        self.state
            .get_filtered()
            .into_iter()
            .map(|item| self.item_height_for(item, list_w, font))
            .sum()
    }

    fn item_height_for(&self, item: &SettingsItem, list_width: f32, font: &FontMetrics) -> f32 {
        let mut h = item_height(item, list_width, font);
        if item.value_type == SettingsValueType::Object
            && self.expanded_object_tables.contains(&item.key)
        {
            let rows = item
                .current_value
                .as_object()
                .map_or(0, Map::len);
            h += 32.0 + rows as f32 * 26.0;
        }
        if item.is_deprecated() {
            h += 20.0;
        }
        if self.is_item_locked_by_restricted_mode(item) {
            h += 20.0;
        }
        if self.validation_errors.contains_key(&item.key) {
            h += 20.0;
        }
        h
    }

    fn commit_editing_buffer(&mut self, key: &str) {
        let vtype = self
            .state
            .all_items
            .iter()
            .find(|i| i.key == key)
            .map(|i| i.value_type.clone());
        let Some(vtype) = vtype else {
            return;
        };

        match vtype {
            SettingsValueType::String => {
                self.handle_action(SettingsUiAction::SetString(
                    key.to_string(),
                    self.editing_buffer.clone(),
                ));
            }
            SettingsValueType::Color => {
                let candidate = self.editing_buffer.trim().to_string();
                if parse_hex_color(&candidate).is_some() {
                    self.validation_errors.remove(key);
                    self.handle_action(SettingsUiAction::SetString(key.to_string(), candidate));
                } else {
                    self.validation_errors.insert(
                        key.to_string(),
                        "Invalid hex color (expected #RGB, #RGBA, #RRGGBB, or #RRGGBBAA)."
                            .to_string(),
                    );
                }
            }
            SettingsValueType::Number => match self.editing_buffer.trim().parse::<f64>() {
                Ok(num) if num.is_finite() => {
                    self.handle_action(SettingsUiAction::SetNumber(key.to_string(), num));
                }
                _ => {
                    self.validation_errors
                        .insert(key.to_string(), "Expected a valid number.".to_string());
                }
            },
            SettingsValueType::Object => match serde_json::from_str::<Value>(&self.editing_buffer) {
                Ok(val) if val.is_object() => {
                    self.validation_errors.remove(key);
                    self.handle_action(SettingsUiAction::SetObject(key.to_string(), val));
                }
                _ => {
                    self.validation_errors
                        .insert(key.to_string(), "Expected a valid JSON object.".to_string());
                }
            },
            SettingsValueType::Array => match serde_json::from_str::<Value>(&self.editing_buffer) {
                Ok(Value::Array(arr)) => {
                    let strings: Vec<String> = arr
                        .into_iter()
                        .map(|v| match v {
                            Value::String(s) => s,
                            other => other.to_string(),
                        })
                        .collect();
                    self.validation_errors.remove(key);
                    self.handle_action(SettingsUiAction::SetArray(key.to_string(), strings));
                }
                _ => {
                    self.validation_errors
                        .insert(key.to_string(), "Expected a valid JSON array.".to_string());
                }
            },
            _ => {}
        }
    }

    pub fn handle_action(&mut self, action: SettingsUiAction) {
        self.last_action = Some(action.clone());
        match action {
            SettingsUiAction::Open => {
                self.state.open();
                if let Some(cfg) = self.config.clone() {
                    self.sync_from_config(&cfg);
                }
            }
            SettingsUiAction::Close => self.state.close(),
            SettingsUiAction::Search(q) => {
                let parsed = ParsedSettingsQuery::parse(&q);
                if parsed.lang_filter != self.active_language_override {
                    self.active_language_override = parsed.lang_filter;
                    if let Some(cfg) = self.config.clone() {
                        self.sync_from_config(&cfg);
                    }
                }
                self.state.apply_search(&q);
                self.scroll_top = 0.0;
            }
            SettingsUiAction::SelectCategory(cat) => {
                self.state.select_category(&cat);
                self.scroll_top = 0.0;
            }
            SettingsUiAction::SetScope(scope) => {
                self.set_scope(scope);
                self.scroll_top = 0.0;
            }
            SettingsUiAction::SetLanguageOverride(lang) => {
                self.set_language_override(lang);
                self.scroll_top = 0.0;
            }
            SettingsUiAction::OpenSettingsJson => {
                self.open_json_requested = Some(self.active_scope.clone());
            }
            SettingsUiAction::ToggleBool(key, val) => {
                self.update_and_sync_value(&key, Value::Bool(val));
            }
            SettingsUiAction::SetString(key, val) => {
                self.update_and_sync_value(&key, Value::String(val));
            }
            SettingsUiAction::SetNumber(key, val) => {
                // Use integer representation when possible for cleaner JSON
                let json_val = if val.fract() == 0.0 && val.abs() < 1e15 {
                    serde_json::json!(val as i64)
                } else {
                    serde_json::json!(val)
                };
                self.update_and_sync_value(&key, json_val);
            }
            SettingsUiAction::SetObject(key, val) => {
                self.update_and_sync_value(&key, val);
            }
            SettingsUiAction::SetArray(key, items) => {
                let arr = Value::Array(items.into_iter().map(Value::String).collect());
                self.update_and_sync_value(&key, arr);
            }
            SettingsUiAction::ResetToDefault(key) => {
                self.validation_errors.remove(&key);
                self.state.reset_to_default(&key);
                let target = self.active_scope.to_configuration_target();
                if let Some(cfg) = &self.config {
                    if let Some(lang) = self.active_language_override.as_deref() {
                        let _ = update_language_override_in_config(cfg, target, lang, &key, None);
                    } else {
                        cfg.reset(&key, target);
                    }
                    if let Some(idx) = self.state.all_items.iter().position(|i| i.key == key) {
                        let eff = Self::effective_value_from_config(
                        &self.active_scope,
                        self.active_language_override.as_deref(),
                        cfg,
                        &self.state.all_items[idx],
                    );
                        self.state.all_items[idx].current_value = eff;
                    }
                }
                if let Some(path) = self.active_scope_settings_path() {
                    let _ = self.flush_pending_writes(&path);
                }
            }
        }
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !self.state.is_open || !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        for target in self.hit_targets.read().iter() {
            match target {
                SettingsHitTarget::SearchBar(r)
                | SettingsHitTarget::TextInput { rect: r, .. }
                | SettingsHitTarget::ArrayItemInput { rect: r, .. }
                | SettingsHitTarget::ObjectEntryValueInput { rect: r, .. } => {
                    if r.contains(pos) {
                        return CursorShape::Text;
                    }
                }
                SettingsHitTarget::ScopeTab { rect: r, .. }
                | SettingsHitTarget::OpenSettingsJson(r)
                | SettingsHitTarget::Category { rect: r, .. }
                | SettingsHitTarget::ToggleBool { rect: r, .. }
                | SettingsHitTarget::EnumOption { rect: r, .. }
                | SettingsHitTarget::ArrayAddButton { rect: r, .. }
                | SettingsHitTarget::ArrayMoveUp { rect: r, .. }
                | SettingsHitTarget::ArrayMoveDown { rect: r, .. }
                | SettingsHitTarget::ArrayRemove { rect: r, .. }
                | SettingsHitTarget::ObjectToggleTable { rect: r, .. }
                | SettingsHitTarget::ObjectAddEntry { rect: r, .. }
                | SettingsHitTarget::ObjectRemoveEntry { rect: r, .. }
                | SettingsHitTarget::EnumDropdown { rect: r, .. }
                | SettingsHitTarget::ItemGear { rect: r, .. }
                | SettingsHitTarget::GearMenuItem { rect: r, .. } => {
                    if r.contains(pos) {
                        return CursorShape::Pointer;
                    }
                }
            }
        }
        CursorShape::Default
    }

    /// Produce a flat list of display lines suitable for diagnostics/text inspection.
    pub fn render_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.state.is_open {
            return lines;
        }

        lines.push(format!("search:{}", self.state.search_query));
        lines.push(format!("scope:{}", self.active_scope.label()));
        if let Some(lang) = &self.active_language_override {
            lines.push(format!("lang:[{lang}]"));
        }

        for cat in &self.state.categories {
            lines.push(format!("category:{}:{}", cat.id, cat.label));
        }

        for item in self.state.get_filtered() {
            let val_str = format_value_for_input(&item.current_value);
            let type_str = match &item.value_type {
                SettingsValueType::Bool => "bool".to_owned(),
                SettingsValueType::String => "string".to_owned(),
                SettingsValueType::Number => "number".to_owned(),
                SettingsValueType::Object => "object".to_owned(),
                SettingsValueType::Array => "array".to_owned(),
                SettingsValueType::Color => "color".to_owned(),
                SettingsValueType::Enum(opts) => format!("enum:{}", opts.join(",")),
            };
            lines.push(format!("item:{}:{}:{}:{}", item.key, item.title, val_str, type_str));
        }
        lines
    }
}

fn format_value_for_input(val: &Value) -> String {
    match val {
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Break `text` into lines no wider than `max_w` at word boundaries.
fn wrap_text_lines(text: &str, max_w: f32, font: &FontMetrics, size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if !line.is_empty() && font.text_width_sized(&candidate, size) > max_w {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn format_enum_label(opt: &str) -> String {
    match opt {
        "\n" => "\\n".to_string(),
        "\r\n" => "\\r\\n".to_string(),
        other => other.to_string(),
    }
}

fn key_event_to_char(key: &KeyEvent) -> Option<char> {
    if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta {
        return None;
    }
    if let Some(ref txt) = key.text {
        let mut chars = txt.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if !ch.is_control() {
                return Some(ch);
            }
        }
    }
    match key.key {
        KeyCode::Char(c) => Some(if key.modifiers.shift {
            c.to_ascii_uppercase()
        } else {
            c
        }),
        KeyCode::Space => Some(' '),
        _ => None,
    }
}

fn compute_list_layout(bounds: Rect) -> (Rect, Rect) {
    let search_bar_h = 40.0f32;
    let body_y = bounds.min_y() + search_bar_h;
    let body_h = (bounds.height() - search_bar_h).max(0.0);
    let sidebar_w = (bounds.width() * 0.25)
        .clamp(150.0, 200.0)
        .min(bounds.width() * 0.45);
    let sidebar_rect = Rect::from_xywh(bounds.min_x(), body_y, sidebar_w, body_h);
    let list_rect = Rect::from_xywh(
        bounds.min_x() + sidebar_w,
        body_y,
        (bounds.width() - sidebar_w).max(0.0),
        body_h,
    );
    (sidebar_rect, list_rect)
}

/// Width of the gutter left of each setting that holds its gear button.
const ITEM_GEAR_GUTTER: f32 = 22.0;

/// Top of a setting's title line, its description (or check box) line and its control.
const ITEM_TITLE_Y: f32 = 8.0;
const ITEM_SECOND_LINE_Y: f32 = 30.0;
const ITEM_CONTROL_Y: f32 = 52.0;

fn item_height(item: &SettingsItem, _list_width: f32, _font: &FontMetrics) -> f32 {
    // Same padding for every setting: 8 px above the title, 14 px under the last line.
    let base_h = ITEM_CONTROL_Y + 24.0 + 14.0;
    match &item.value_type {
        SettingsValueType::Bool => ITEM_SECOND_LINE_Y + 18.0 + 14.0,
        SettingsValueType::Array => {
            let len = item.current_value.as_array().map_or(0, Vec::len);
            base_h + 26.0 + len as f32 * 26.0
        }
        _ => base_h,
    }
}

impl View for SettingsUiView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive()
            || !font.is_finite()
            || !(bounds.min_y() + 40.0).is_finite()
        {
            return;
        }
        *self.last_font.write() = font.clone();
        scene.push_quad(Quad::new(bounds).with_background(theme.editor_background));

        let mut targets = Vec::new();

        // 1. Top Search Bar + Scope Tabs (`User` / `Workspace` / `Folder`) + `Open Settings (JSON)`
        let search_bar_h = 40.0f32;
        let search_bar_area =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), search_bar_h);
        scene.push_quad(
            Quad::new(search_bar_area)
                .with_background(theme.editor_background)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let show_toolbar_controls = bounds.width() >= 480.0;
        let mut right_toolbar_x = bounds.max_x() - 12.0;
        if show_toolbar_controls {
            let json_label = "Open Settings (JSON)";
            let json_w = (font.text_width_sized(json_label, font.font_size * 0.82) + 14.0).max(110.0);
            let json_x = (right_toolbar_x - json_w).max(bounds.min_x() + 180.0);
            let json_rect = Rect::from_xywh(json_x, bounds.min_y() + 7.0, json_w, 26.0);
            scene.push_quad(
                Quad::new(json_rect)
                    .with_background(theme.widgets.button_secondary_bg)
                    .with_border(theme.panel_border, 1.0)
                    .with_corner_radius(3.0),
            );
            scene.push_text(
                GlyphRun::new(
                    json_label.to_string(),
                    Point::new(json_rect.min_x() + 7.0, json_rect.min_y() + 5.0),
                    json_rect,
                    theme.chrome.button_secondary_fg,
                    font.font_size * 0.82,
                )
                .with_font_metrics(font),
            );
            if let Some(clipped) = json_rect.intersect(&bounds) {
                targets.push(SettingsHitTarget::OpenSettingsJson(clipped));
            }
            right_toolbar_x = json_x - 8.0;

            let mut scopes = vec![
                ("User".to_string(), SettingsScope::User),
                ("Workspace".to_string(), SettingsScope::Workspace),
            ];
            for (fname, fpath) in &self.workspace_folders {
                if !fpath.as_os_str().is_empty() {
                    scopes.push((
                        format!("Folder: {fname}"),
                        SettingsScope::Folder(fpath.clone()),
                    ));
                }
            }
            for (label, scope) in scopes.into_iter().rev() {
                let tab_w = (font.text_width_sized(&label, font.font_size * 0.82) + 12.0).max(46.0);
                let tab_x = (right_toolbar_x - tab_w).max(bounds.min_x() + 160.0);
                if tab_x <= bounds.min_x() + 160.0 {
                    break;
                }
                let tab_rect = Rect::from_xywh(tab_x, bounds.min_y() + 7.0, tab_w, 26.0);
                let active = self.active_scope == scope;
                // VS Code's scope switcher is a row of text tabs; the active one is underlined.
                if active {
                    scene.push_quad(
                        Quad::new(Rect::from_xywh(
                            tab_rect.min_x() + 4.0,
                            tab_rect.max_y() - 2.0,
                            (tab_rect.width() - 8.0).max(0.0),
                            1.0,
                        ))
                        .with_background(theme.chrome.panel_title_active_border),
                    );
                }
                scene.push_text(
                    GlyphRun::new(
                        label,
                        Point::new(
                            tab_rect.min_x() + 6.0,
                            tab_rect.min_y() + (tab_rect.height() - font.line_height) * 0.5,
                        ),
                        tab_rect,
                        if active {
                            theme.chrome.panel_title_active_fg
                        } else {
                            theme.chrome.panel_title_inactive_fg
                        },
                        font.font_size * 0.82,
                    )
                    .with_font_metrics(font),
                );
                if let Some(clipped) = tab_rect.intersect(&bounds) {
                    targets.push(SettingsHitTarget::ScopeTab {
                        scope,
                        rect: clipped,
                    });
                }
                right_toolbar_x = tab_x - 4.0;
            }
        }

        let search_w = (right_toolbar_x - (bounds.min_x() + 12.0) - 6.0)
            .max((bounds.width() - 24.0).min(140.0))
            .max(0.0);
        let search_rect = Rect::from_xywh(
            bounds.min_x() + 12.0,
            bounds.min_y() + 6.0,
            if show_toolbar_controls {
                search_w
            } else {
                (bounds.width() - 24.0).max(0.0)
            },
            28.0,
        );
        let search_focused = self.focus == SettingsFocus::Search;
        let search_border = if search_focused {
            theme.focus_border
        } else {
            theme.command_palette_border
        };
        scene.push_quad(
            Quad::new(search_rect)
                .with_background(theme.command_palette_bg)
                .with_border(search_border, 1.0)
                .with_corner_radius(4.0),
        );
        if let Some(clipped_search) = search_rect.intersect(&bounds) {
            targets.push(SettingsHitTarget::SearchBar(clipped_search));
        }

        let search_text_x = search_rect.min_x() + 8.0;
        let search_text_y = search_rect.min_y() + (search_rect.height() - font.line_height) / 2.0;
        if self.state.search_query.is_empty() {
            scene.push_text(GlyphRun::new(
                "Search settings...".to_string(),
                Point::new(search_text_x, search_text_y),
                search_rect,
                theme.tab_inactive_fg,
                font.font_size * 0.9,
            ).with_font_metrics(font));
        } else {
            scene.push_text(GlyphRun::new(
                self.state.search_query.clone(),
                Point::new(search_text_x, search_text_y),
                search_rect,
                theme.command_palette_fg,
                font.font_size * 0.9,
            ).with_font_metrics(font));
        }

        if search_focused {
            let cursor_x = search_text_x + font.text_width(&self.state.search_query);
            scene.push_quad(
                Quad::new(Rect::from_xywh(
                    cursor_x,
                    search_rect.min_y() + 5.0,
                    1.5,
                    search_rect.height() - 10.0,
                ))
                .with_background(theme.editor_cursor),
            );
        }

        // 2. Body: Left Category Sidebar + Right Settings List
        let (sidebar_rect, list_rect) = compute_list_layout(bounds);
        let body_y = sidebar_rect.min_y();
        let sidebar_w = sidebar_rect.width();

        scene.push_quad(
            Quad::new(sidebar_rect)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        scene.push_clip(sidebar_rect);
        let cat_row_h = 24.0f32;
        let mut cat_y = body_y + 6.0;

        let nonempty = {
            let mut cache = self.toc_nonempty.write();
            if cache.0 != self.state.all_items.len() || cache.1.is_empty() {
                *cache = (
                    self.state.all_items.len(),
                    self.state.nonempty_categories(),
                );
            }
            cache.1.clone()
        };
        for (id, label, indent, expanded) in self.state.toc_rows(&nonempty) {
            let row_rect = Rect::from_xywh(sidebar_rect.min_x(), cat_y, sidebar_w, cat_row_h);
            if cat_y + cat_row_h <= sidebar_rect.max_y() {
                let is_selected = self.state.selected_category == id;
                if is_selected {
                    scene.push_quad(
                        Quad::new(row_rect).with_background(theme.list_active_selection_bg),
                    );
                }
                let text_color = if is_selected {
                    theme.tab_active_fg
                } else {
                    theme.sidebar_fg
                };
                let label_origin = Point::new(
                    sidebar_rect.min_x() + indent,
                    cat_y + (cat_row_h - font.line_height) / 2.0,
                );
                if let Some(expanded) = expanded {
                    // A group: its twistie, then its name.
                    let chevron = if expanded { "chevron-down" } else { "chevron-right" };
                    rustcode_platform::render::push_label_glyph_runs(
                        scene,
                        &format!("$({chevron}) {label}"),
                        Point::new(label_origin.x - 6.0, label_origin.y),
                        row_rect,
                        font,
                        font.font_size * 0.9,
                        text_color,
                        false,
                        false,
                        false,
                    );
                } else {
                    scene.push_text(GlyphRun::new(
                        label,
                        label_origin,
                        row_rect,
                        text_color,
                        font.font_size * 0.9,
                    ).with_font_metrics(font));
                }
                if let Some(clipped_cat) = row_rect.intersect(&sidebar_rect) {
                    targets.push(SettingsHitTarget::Category {
                        id,
                        rect: clipped_cat,
                    });
                }
            }
            cat_y += cat_row_h;
        }
        scene.pop_clip();

        // 3. Right Settings List
        scene.push_clip(list_rect);

        let filtered = self.state.get_filtered();
        let item_heights: Vec<f32> = filtered
            .iter()
            .map(|item| self.item_height_for(item, list_rect.width(), font))
            .collect();
        let total_h: f32 = item_heights.iter().sum();
        *self.last_content_height.write() = total_h;

        let max_scroll = (total_h - list_rect.height()).max(0.0);
        let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top
        } else {
            0.0
        };
        let clamped_scroll = safe_scroll.clamp(0.0, max_scroll);
        let mut cur_y = list_rect.min_y() - clamped_scroll;
        let mut item_rows: Vec<(String, Rect)> = Vec::new();
        // Open dropdown: setting key, options, option descriptions, current value, anchor row.
        type DropdownAnchor = (String, Vec<String>, Vec<String>, String, Rect);
        let mut dropdown_anchor: Option<DropdownAnchor> = None;
        let mut gear_anchor: Option<(String, bool, Rect)> = None;

        if filtered.is_empty() {
            scene.push_text(GlyphRun::new(
                "No settings found matching the current filter.".to_string(),
                Point::new(list_rect.min_x() + 16.0, list_rect.min_y() + 16.0),
                list_rect,
                theme.editor_line_number,
                font.font_size * 0.95,
            ).with_font_metrics(font));
        } else {
            for (item, item_h) in filtered.into_iter().zip(item_heights) {
                let row_rect = Rect::from_xywh(list_rect.min_x(), cur_y, list_rect.width(), item_h);
                if cur_y + item_h > list_rect.min_y() && cur_y < list_rect.max_y() {
                    let is_modified = item.current_value != item.default_value;
                    // VS Code keeps a gutter left of each setting for its gear button; the
                    // setting's contents (modified bar, title, controls) start after it.
                    let contents_x = row_rect.min_x() + ITEM_GEAR_GUTTER;
                    if is_modified {
                        scene.push_quad(
                            Quad::new(Rect::from_xywh(
                                contents_x + 4.0,
                                cur_y + 6.0,
                                2.0,
                                item_h - 12.0,
                            ))
                            .with_background(theme.chrome.settings_modified),
                        );
                    }

                    let content_x = contents_x + 14.0;
                    item_rows.push((item.key.clone(), row_rect));
                    // `Editor: Font Size`: the key's sections as a plain prefix, then the bold
                    // label. The raw ID lives in the gear menu (Copy Setting ID).
                    let (title_prefix, title_label) =
                        setting_display_title(&item.key, &item.title);
                    let title_size = font.font_size * 0.95;
                    let title_y = cur_y + ITEM_TITLE_Y;
                    let prefix_w = font.text_width_sized(&title_prefix, title_size);
                    let label_w = font.text_width_sized(&title_label, title_size);
                    if !title_prefix.is_empty() {
                        scene.push_text(
                            GlyphRun::new(
                                title_prefix,
                                Point::new(content_x, title_y),
                                Rect::from_xywh(content_x, title_y, prefix_w + 2.0, font.line_height),
                                theme.chrome.settings_header_fg,
                                title_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    scene.push_text(
                        GlyphRun::new(
                            title_label,
                            Point::new(content_x + prefix_w, title_y),
                            Rect::from_xywh(
                                content_x + prefix_w,
                                title_y,
                                label_w + 4.0,
                                font.line_height,
                            ),
                            theme.chrome.settings_header_fg,
                            title_size,
                        )
                        .with_font_metrics(font)
                        .with_style(true, false, false),
                    );

                    // Gear ("More Actions...") in the left gutter beside the title, on the hovered
                    // row or the one whose menu is open, like VS Code. Reset Setting is in its menu.
                    let gear_open = self.open_gear_menu.as_deref() == Some(item.key.as_str());
                    if gear_open || self.hovered_item.as_deref() == Some(item.key.as_str()) {
                        let gear_rect = Rect::from_xywh(
                            row_rect.min_x(),
                            title_y - 2.0,
                            ITEM_GEAR_GUTTER,
                            22.0,
                        );
                        if gear_open {
                            crate::hover::push_toolbar_hover(scene, gear_rect, theme);
                        }
                        crate::hover::push_centered_codicon(
                            scene,
                            "$(gear)",
                            gear_rect,
                            16.0,
                            theme.interactive.icon_foreground,
                            font,
                        );
                        if let Some(clipped) = gear_rect.intersect(&list_rect) {
                            targets.push(SettingsHitTarget::ItemGear {
                                key: item.key.clone(),
                                rect: clipped,
                            });
                        }
                        if gear_open {
                            gear_anchor = Some((item.key.clone(), is_modified, gear_rect));
                        }
                    }

                    // Booleans put the check box in front of the description, like VS Code.
                    // Every setting keeps the same gap between its title and the next line.
                    let is_bool = matches!(item.value_type, SettingsValueType::Bool);
                    let box_size = crate::checkbox::checkbox_size(font);
                    let desc_x = if is_bool {
                        content_x + box_size + 8.0
                    } else {
                        content_x
                    };
                    let desc_y = cur_y + ITEM_SECOND_LINE_Y;
                    scene.push_text(GlyphRun::new(
                        item.description.clone(),
                        Point::new(desc_x, desc_y),
                        row_rect,
                        theme.sidebar_fg,
                        font.font_size * 0.85,
                    ).with_font_metrics(font));

                    let ctrl_y = cur_y + ITEM_CONTROL_Y;
                    let ctrl_h = 24.0f32;
                    match &item.value_type {
                        SettingsValueType::Bool => {
                            let checked = item.current_value.as_bool().unwrap_or(false);
                            let desc_line_h = font.line_height * 0.85;
                            let box_y = desc_y + (desc_line_h - box_size) * 0.5;
                            let box_rect = Rect::from_xywh(content_x, box_y, box_size, box_size);
                            crate::checkbox::push_checkbox(scene, box_rect, checked, theme, font);
                            // The description next to the box toggles it too.
                            let desc_w = font
                                .text_width_sized(&item.description, font.font_size * 0.85)
                                .min((row_rect.max_x() - desc_x).max(0.0));
                            let hit_rect = Rect::from_xywh(
                                content_x,
                                box_y.min(desc_y),
                                (desc_x - content_x) + desc_w,
                                box_size.max(desc_line_h),
                            );
                            if let Some(clipped) = hit_rect.intersect(&list_rect) {
                                targets.push(SettingsHitTarget::ToggleBool {
                                    key: item.key.clone(),
                                    rect: clipped,
                                });
                            }
                        }
                        SettingsValueType::Enum(opts) => {
                            // A dropdown, like VS Code (its list opens on click).
                            let cur_str = item.current_value.as_str().unwrap_or("");
                            let opt_size = font.font_size * 0.85;
                            let widest = opts
                                .iter()
                                .map(|o| font.text_width_sized(&format_enum_label(o), opt_size))
                                .fold(0.0f32, f32::max);
                            let max_w = (list_rect.max_x() - 14.0 - content_x).max(60.0);
                            let box_w = (widest + 36.0).clamp(60.0_f32.min(max_w), max_w);
                            let box_rect = Rect::from_xywh(content_x, ctrl_y, box_w, ctrl_h);
                            let is_open =
                                self.open_enum_dropdown.as_deref() == Some(item.key.as_str());
                            scene.push_quad(
                                Quad::new(box_rect)
                                    .with_background(theme.chrome.dropdown_bg)
                                    .with_border(
                                        if is_open {
                                            theme.focus_border
                                        } else {
                                            theme.chrome.dropdown_border
                                        },
                                        1.0,
                                    )
                                    .with_corner_radius(2.0),
                            );
                            scene.push_text(
                                GlyphRun::new(
                                    format_enum_label(cur_str),
                                    Point::new(
                                        box_rect.min_x() + 8.0,
                                        box_rect.min_y()
                                            + (box_rect.height() - font.line_height) * 0.5,
                                    ),
                                    Rect::from_xywh(
                                        box_rect.min_x() + 8.0,
                                        box_rect.min_y(),
                                        (box_rect.width() - 30.0).max(0.0),
                                        box_rect.height(),
                                    ),
                                    theme.chrome.dropdown_fg,
                                    opt_size,
                                )
                                .with_font_metrics(font),
                            );
                            crate::hover::push_centered_codicon(
                                scene,
                                "$(chevron-down)",
                                Rect::from_xywh(
                                    box_rect.max_x() - 22.0,
                                    box_rect.min_y(),
                                    20.0,
                                    box_rect.height(),
                                ),
                                14.0,
                                theme.chrome.dropdown_fg,
                                font,
                            );
                            if let Some(clipped) = box_rect.intersect(&list_rect) {
                                targets.push(SettingsHitTarget::EnumDropdown {
                                    key: item.key.clone(),
                                    rect: clipped,
                                });
                            }
                            if is_open {
                                dropdown_anchor = Some((
                                    item.key.clone(),
                                    opts.clone(),
                                    item.enum_descriptions.clone(),
                                    cur_str.to_string(),
                                    box_rect,
                                ));
                            }
                        }
                        SettingsValueType::Color => {
                            let is_focused = matches!(
                                &self.focus,
                                SettingsFocus::ItemInput(k) if k == &item.key
                            );
                            let display_val = if is_focused {
                                self.editing_buffer.clone()
                            } else {
                                format_value_for_input(&item.current_value)
                            };
                            let swatch_size = ctrl_h;
                            let swatch_rect = Rect::from_xywh(content_x, ctrl_y, swatch_size, swatch_size);
                            let swatch_color = parse_hex_color(&display_val)
                                .unwrap_or_else(|| Rgba::new(0.5, 0.5, 0.5, 1.0));
                            scene.push_quad(
                                Quad::new(swatch_rect)
                                    .with_background(swatch_color)
                                    .with_border(theme.panel_border, 1.0)
                                    .with_corner_radius(3.0),
                            );
                            let input_x = swatch_rect.max_x() + 8.0;
                            let input_w = (row_rect.width() - 60.0).clamp(0.0, 180.0);
                            let input_rect = Rect::from_xywh(input_x, ctrl_y, input_w, ctrl_h);
                            scene.push_quad(
                                Quad::new(input_rect)
                                    .with_background(theme.widgets.input_bg)
                                    .with_border(
                                        if is_focused {
                                            theme.focus_border
                                        } else {
                                            theme.chrome.settings_input_border
                                        },
                                        1.0,
                                    )
                                    .with_corner_radius(3.0),
                            );
                            scene.push_text(
                                GlyphRun::new(
                                    display_val,
                                    Point::new(input_rect.min_x() + 6.0, ctrl_y + 4.0),
                                    input_rect,
                                    theme.command_palette_fg,
                                    font.font_size * 0.9,
                                )
                                .with_font_metrics(font),
                            );
                            if let Some(clipped_input) = input_rect.intersect(&list_rect) {
                                targets.push(SettingsHitTarget::TextInput {
                                    key: item.key.clone(),
                                    rect: clipped_input,
                                });
                            }
                        }
                        SettingsValueType::Array => {
                            let arr_items: Vec<String> = item
                                .current_value
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .map(|v| match v {
                                            Value::String(s) => s.clone(),
                                            other => other.to_string(),
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let mut ay = ctrl_y;
                            let row_w = (row_rect.width() - 28.0).clamp(0.0, 380.0);
                            for (arr_idx, entry) in arr_items.iter().enumerate() {
                                let is_arr_focused = matches!(
                                    &self.focus,
                                    SettingsFocus::ArrayItem { key: k, index: Some(i) }
                                        if k == &item.key && *i == arr_idx
                                );
                                let val_text = if is_arr_focused {
                                    self.editing_buffer.clone()
                                } else {
                                    entry.clone()
                                };
                                let btn_w = 22.0;
                                let text_w = (row_w - btn_w * 3.0 - 12.0).max(40.0);
                                let entry_r = Rect::from_xywh(content_x, ay, text_w, 22.0);
                                scene.push_quad(
                                    Quad::new(entry_r)
                                        .with_background(theme.widgets.input_bg)
                                        .with_border(
                                            if is_arr_focused {
                                                theme.focus_border
                                            } else {
                                                theme.chrome.settings_input_border
                                            },
                                            1.0,
                                        )
                                        .with_corner_radius(2.0),
                                );
                                scene.push_clip(entry_r);
                                scene.push_text(
                                    GlyphRun::new(
                                        val_text,
                                        Point::new(entry_r.min_x() + 6.0, ay + 3.0),
                                        entry_r,
                                        theme.command_palette_fg,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                                scene.pop_clip();
                                if let Some(clipped) = entry_r.intersect(&list_rect) {
                                    targets.push(SettingsHitTarget::ArrayItemInput {
                                        key: item.key.clone(),
                                        index: arr_idx,
                                        rect: clipped,
                                    });
                                }
                                let up_r = Rect::from_xywh(entry_r.max_x() + 4.0, ay, btn_w, 22.0);
                                let down_r = Rect::from_xywh(up_r.max_x() + 3.0, ay, btn_w, 22.0);
                                let del_r = Rect::from_xywh(down_r.max_x() + 3.0, ay, btn_w, 22.0);
                                for (lbl, br) in [("↑", up_r), ("↓", down_r), ("✕", del_r)] {
                                    scene.push_quad(
                                        Quad::new(br)
                                            .with_background(theme.widgets.button_secondary_bg)
                                            .with_border(theme.panel_border, 1.0)
                                            .with_corner_radius(2.0),
                                    );
                                    scene.push_text(
                                        GlyphRun::new(
                                            lbl.to_string(),
                                            Point::new(br.min_x() + 6.0, ay + 3.0),
                                            br,
                                            theme.chrome.button_secondary_fg,
                                            font.font_size * 0.82,
                                        )
                                        .with_font_metrics(font),
                                    );
                                }
                                if let Some(c) = up_r.intersect(&list_rect) {
                                    targets.push(SettingsHitTarget::ArrayMoveUp {
                                        key: item.key.clone(),
                                        index: arr_idx,
                                        rect: c,
                                    });
                                }
                                if let Some(c) = down_r.intersect(&list_rect) {
                                    targets.push(SettingsHitTarget::ArrayMoveDown {
                                        key: item.key.clone(),
                                        index: arr_idx,
                                        rect: c,
                                    });
                                }
                                if let Some(c) = del_r.intersect(&list_rect) {
                                    targets.push(SettingsHitTarget::ArrayRemove {
                                        key: item.key.clone(),
                                        index: arr_idx,
                                        rect: c,
                                    });
                                }
                                ay += 26.0;
                            }
                            let add_w = 84.0;
                            let add_r = Rect::from_xywh(content_x, ay, add_w, 22.0);
                            scene.push_quad(
                                Quad::new(add_r)
                                    .with_background(theme.widgets.button_bg)
                                    .with_border(theme.chrome.button_border, 1.0)
                                    .with_corner_radius(3.0),
                            );
                            scene.push_text(
                                GlyphRun::new(
                                    "+ Add Item".to_string(),
                                    Point::new(add_r.min_x() + 8.0, ay + 3.0),
                                    add_r,
                                    theme.chrome.button_fg,
                                    font.font_size * 0.82,
                                )
                                .with_font_metrics(font),
                            );
                            if let Some(c) = add_r.intersect(&list_rect) {
                                targets.push(SettingsHitTarget::ArrayAddButton {
                                    key: item.key.clone(),
                                    rect: c,
                                });
                            }
                        }
                        SettingsValueType::String
                        | SettingsValueType::Number
                        | SettingsValueType::Object => {
                            let is_focused = matches!(
                                &self.focus,
                                SettingsFocus::ItemInput(k) if k == &item.key
                            );
                            let display_val = if is_focused {
                                self.editing_buffer.clone()
                            } else {
                                format_value_for_input(&item.current_value)
                            };
                            let input_w = (row_rect.width() - 28.0).clamp(0.0, 320.0);
                            let input_rect = Rect::from_xywh(content_x, ctrl_y, input_w, ctrl_h);
                            let border = if is_focused {
                                theme.focus_border
                            } else {
                                theme.command_palette_border
                            };
                            scene.push_quad(
                                Quad::new(input_rect)
                                    .with_background(theme.widgets.input_bg)
                                    .with_border(
                                        if border == theme.command_palette_border {
                                            theme.chrome.settings_input_border
                                        } else {
                                            border
                                        },
                                        1.0,
                                    )
                                    .with_corner_radius(3.0),
                            );
                            // Long values stay inside the box; while typing the end is in view.
                            let value_size = font.font_size * 0.9;
                            let value_clip = Rect::from_xywh(
                                input_rect.min_x() + 5.0,
                                input_rect.min_y(),
                                (input_rect.width() - 10.0).max(0.0),
                                input_rect.height(),
                            );
                            let value_w = font.text_width_sized(&display_val, value_size);
                            let shift = if is_focused {
                                (value_w + 4.0 - value_clip.width()).max(0.0)
                            } else {
                                0.0
                            };
                            scene.push_clip(value_clip);
                            scene.push_text(GlyphRun::new(
                                display_val.clone(),
                                Point::new(input_rect.min_x() + 6.0 - shift, ctrl_y + 4.0),
                                input_rect,
                                theme.command_palette_fg,
                                value_size,
                            ).with_font_metrics(font));
                            scene.pop_clip();
                            if is_focused {
                                let cursor_x = input_rect.min_x() + 6.0 - shift + value_w;
                                scene.push_quad(
                                    Quad::new(Rect::from_xywh(
                                        cursor_x,
                                        input_rect.min_y() + 4.0,
                                        1.5,
                                        ctrl_h - 8.0,
                                    ))
                                    .with_background(theme.editor_cursor),
                                );
                            }
                            if let Some(clipped_input) = input_rect.intersect(&list_rect) {
                                targets.push(SettingsHitTarget::TextInput {
                                    key: item.key.clone(),
                                    rect: clipped_input,
                                });
                            }

                            // Interactive Object key-value table editor toggle & expanded table
                            if item.value_type == SettingsValueType::Object {
                                let tbl_open = self.expanded_object_tables.contains(&item.key);
                                let toggle_lbl = if tbl_open { "Hide Table" } else { "Edit Table" };
                                let toggle_w = 78.0;
                                let toggle_x = input_rect.max_x() + 8.0;
                                if toggle_x + toggle_w <= row_rect.max_x() - 8.0 {
                                    let toggle_r = Rect::from_xywh(toggle_x, ctrl_y, toggle_w, ctrl_h);
                                    scene.push_quad(
                                        Quad::new(toggle_r)
                                            .with_background(theme.widgets.button_secondary_bg)
                                            .with_border(theme.panel_border, 1.0)
                                            .with_corner_radius(3.0),
                                    );
                                    scene.push_text(
                                        GlyphRun::new(
                                            toggle_lbl.to_string(),
                                            Point::new(toggle_r.min_x() + 8.0, ctrl_y + 4.0),
                                            toggle_r,
                                            theme.chrome.button_secondary_fg,
                                            font.font_size * 0.82,
                                        )
                                        .with_font_metrics(font),
                                    );
                                    if let Some(c) = toggle_r.intersect(&list_rect) {
                                        targets.push(SettingsHitTarget::ObjectToggleTable {
                                            key: item.key.clone(),
                                            rect: c,
                                        });
                                    }
                                }
                                if tbl_open {
                                    let mut ty = ctrl_y + ctrl_h + 6.0;
                                    let entries: Vec<(String, Value)> = item
                                        .current_value
                                        .as_object()
                                        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                                        .unwrap_or_default();
                                    let key_col_w = 160.0f32.min((row_rect.width() - 80.0) * 0.45).max(60.0);
                                    let val_col_w = 140.0f32.min((row_rect.width() - 80.0) * 0.4).max(50.0);
                                    for (ek, ev) in entries {
                                        let key_r = Rect::from_xywh(content_x, ty, key_col_w, 22.0);
                                        let val_r = Rect::from_xywh(key_r.max_x() + 4.0, ty, val_col_w, 22.0);
                                        let del_r = Rect::from_xywh(val_r.max_x() + 4.0, ty, 22.0, 22.0);
                                        scene.push_quad(
                                            Quad::new(key_r)
                                                .with_background(theme.sidebar_bg)
                                                .with_border(theme.panel_border, 1.0),
                                        );
                                        scene.push_text(
                                            GlyphRun::new(
                                                ek.clone(),
                                                Point::new(key_r.min_x() + 5.0, ty + 3.0),
                                                key_r,
                                                theme.editor_foreground,
                                                font.font_size * 0.82,
                                            )
                                            .with_font_metrics(font),
                                        );
                                        let is_ev_focused = matches!(
                                            &self.focus,
                                            SettingsFocus::ObjectEntryValue { key: k, entry_key: fk }
                                                if k == &item.key && fk == &ek
                                        );
                                        let ev_str = if is_ev_focused {
                                            self.editing_buffer.clone()
                                        } else {
                                            format_value_for_input(&ev)
                                        };
                                        scene.push_quad(
                                            Quad::new(val_r)
                                                .with_background(theme.widgets.input_bg)
                                                .with_border(
                                                    if is_ev_focused {
                                                        theme.focus_border
                                                    } else {
                                                        theme.chrome.settings_input_border
                                                    },
                                                    1.0,
                                                ),
                                        );
                                        scene.push_text(
                                            GlyphRun::new(
                                                ev_str,
                                                Point::new(val_r.min_x() + 5.0, ty + 3.0),
                                                val_r,
                                                theme.command_palette_fg,
                                                font.font_size * 0.82,
                                            )
                                            .with_font_metrics(font),
                                        );
                                        scene.push_quad(
                                            Quad::new(del_r)
                                                .with_background(theme.widgets.button_secondary_bg)
                                                .with_border(theme.panel_border, 1.0),
                                        );
                                        scene.push_text(
                                            GlyphRun::new(
                                                "✕".to_string(),
                                                Point::new(del_r.min_x() + 6.0, ty + 3.0),
                                                del_r,
                                                theme.chrome.button_secondary_fg,
                                                font.font_size * 0.82,
                                            )
                                            .with_font_metrics(font),
                                        );
                                        if let Some(c) = val_r.intersect(&list_rect) {
                                            targets.push(SettingsHitTarget::ObjectEntryValueInput {
                                                key: item.key.clone(),
                                                entry_key: ek.clone(),
                                                rect: c,
                                            });
                                        }
                                        if let Some(c) = del_r.intersect(&list_rect) {
                                            targets.push(SettingsHitTarget::ObjectRemoveEntry {
                                                key: item.key.clone(),
                                                entry_key: ek,
                                                rect: c,
                                            });
                                        }
                                        ty += 26.0;
                                    }
                                    let add_r = Rect::from_xywh(content_x, ty, 90.0, 22.0);
                                    scene.push_quad(
                                        Quad::new(add_r)
                                            .with_background(theme.widgets.button_bg)
                                            .with_border(theme.chrome.button_border, 1.0)
                                            .with_corner_radius(3.0),
                                    );
                                    scene.push_text(
                                        GlyphRun::new(
                                            "+ Add Entry".to_string(),
                                            Point::new(add_r.min_x() + 8.0, ty + 3.0),
                                            add_r,
                                            theme.chrome.button_fg,
                                            font.font_size * 0.82,
                                        )
                                        .with_font_metrics(font),
                                    );
                                    if let Some(c) = add_r.intersect(&list_rect) {
                                        targets.push(SettingsHitTarget::ObjectAddEntry {
                                            key: item.key.clone(),
                                            rect: c,
                                        });
                                    }
                                }
                            }
                        }
                    }

                    // Inline badges: Deprecation warning, Restricted Mode lock notice, Validation errors
                    let mut badge_y = cur_y + item_h - 6.0;
                    if let Some(err) = self.validation_errors.get(&item.key) {
                        badge_y -= 18.0;
                        scene.push_text(
                            GlyphRun::new(
                                format!("Error: {err}"),
                                Point::new(content_x, badge_y),
                                row_rect,
                                theme.editor_error_foreground,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    if self.is_item_locked_by_restricted_mode(item) {
                        badge_y -= 18.0;
                        scene.push_text(
                            GlyphRun::new(
                                "Restricted Mode: This setting is disabled in untrusted workspaces."
                                    .to_string(),
                                Point::new(content_x, badge_y),
                                row_rect,
                                theme.editor_warning_foreground,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    if item.is_deprecated() {
                        badge_y -= 18.0;
                        let dep_msg = item
                            .deprecation_message
                            .as_deref()
                            .unwrap_or("This setting is deprecated.");
                        scene.push_text(
                            GlyphRun::new(
                                format!("Deprecated: {dep_msg}"),
                                Point::new(content_x, badge_y),
                                row_rect,
                                theme.editor_warning_foreground,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
                cur_y += item_h;
            }
        }

        // Open enum list and gear menu draw over the rows; their entries hit-test first.
        let mut overlay_targets = Vec::new();
        if let Some((key, opts, descriptions, cur, anchor)) = dropdown_anchor {
            let row_h = 22.0f32;
            let highlight = self
                .enum_highlight
                .filter(|&i| i < opts.len())
                .or_else(|| opts.iter().position(|o| *o == cur));
            // The highlighted option's enumDescription shows under the list, like VS Code's
            // select box details pane.
            let desc_size = font.font_size * 0.85;
            // With descriptions the list is a little wider than a narrow box, so they can wrap.
            let popup_w = if descriptions.iter().any(|d| !d.trim().is_empty()) {
                anchor
                    .width()
                    .max(240.0)
                    .min((list_rect.max_x() - anchor.min_x()).max(anchor.width()))
            } else {
                anchor.width()
            };
            let desc_lines = highlight
                .and_then(|i| descriptions.get(i))
                .filter(|d| !d.trim().is_empty())
                .map(|d| wrap_text_lines(d, (popup_w - 16.0).max(40.0), font, desc_size))
                .unwrap_or_default();
            let desc_line_h = font.line_height * 0.85 + 2.0;
            let desc_h = if desc_lines.is_empty() {
                0.0
            } else {
                desc_lines.len() as f32 * desc_line_h + 13.0
            };
            let list_h = opts.len() as f32 * row_h + 2.0 + desc_h;
            let below = anchor.max_y() + 1.0;
            let y = if below + list_h <= list_rect.max_y() || anchor.min_y() - list_h < list_rect.min_y() {
                below
            } else {
                anchor.min_y() - 1.0 - list_h
            };
            let popup = Rect::from_xywh(anchor.min_x(), y, popup_w, list_h);
            scene.push_quad(
                Quad::new(popup)
                    .with_background(theme.chrome.dropdown_bg)
                    .with_border(theme.focus_border, 1.0),
            );
            for (i, opt) in opts.iter().enumerate() {
                let r = Rect::from_xywh(
                    popup.min_x() + 1.0,
                    popup.min_y() + 1.0 + i as f32 * row_h,
                    (popup.width() - 2.0).max(0.0),
                    row_h,
                );
                if highlight == Some(i) {
                    scene.push_quad(
                        Quad::new(r)
                            .with_background(theme.list_active_selection_bg)
                            .with_border(theme.focus_border, 1.0),
                    );
                }
                scene.push_text(
                    GlyphRun::new(
                        format_enum_label(opt),
                        Point::new(r.min_x() + 7.0, r.min_y() + (row_h - font.line_height) * 0.5),
                        r,
                        theme.chrome.dropdown_fg,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
                if let Some(clipped) = r.intersect(&list_rect) {
                    overlay_targets.push(SettingsHitTarget::EnumOption {
                        key: key.clone(),
                        value: opt.clone(),
                        rect: clipped,
                    });
                }
            }
            if !desc_lines.is_empty() {
                let sep_y = popup.min_y() + 1.0 + opts.len() as f32 * row_h + 4.0;
                scene.push_quad(
                    Quad::new(Rect::from_xywh(
                        popup.min_x() + 1.0,
                        sep_y,
                        (popup.width() - 2.0).max(0.0),
                        1.0,
                    ))
                    .with_background(theme.chrome.dropdown_border),
                );
                for (n, line) in desc_lines.into_iter().enumerate() {
                    let ly = sep_y + 5.0 + n as f32 * desc_line_h;
                    scene.push_text(
                        GlyphRun::new(
                            line,
                            Point::new(popup.min_x() + 8.0, ly),
                            popup,
                            theme.chrome.dropdown_fg,
                            desc_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
        }
        if let Some((key, is_modified, anchor)) = gear_anchor {
            let mut commands = Vec::new();
            if is_modified {
                commands.push(SettingsGearCommand::ResetSetting);
            }
            commands.push(SettingsGearCommand::CopySettingId);
            commands.push(SettingsGearCommand::CopySettingAsJson);
            let row_h = 24.0f32;
            let menu_w = commands
                .iter()
                .map(|c| font.text_width_sized(c.label(), font.font_size * 0.9))
                .fold(0.0f32, f32::max)
                + 52.0;
            let menu_h = commands.len() as f32 * row_h + 8.0;
            let x = anchor
                .min_x()
                .min(list_rect.max_x() - menu_w - 2.0)
                .max(list_rect.min_x());
            let y = if anchor.max_y() + menu_h <= list_rect.max_y() {
                anchor.max_y() + 2.0
            } else {
                (anchor.min_y() - menu_h - 2.0).max(list_rect.min_y())
            };
            let menu = Rect::from_xywh(x, y, menu_w, menu_h);
            scene.push_quad(
                Quad::new(menu)
                    .with_background(theme.widgets.menu_bg)
                    .with_border(theme.widgets.menu_border, 1.0)
                    .with_corner_radius(5.0),
            );
            for (i, command) in commands.into_iter().enumerate() {
                let r = Rect::from_xywh(
                    menu.min_x() + 4.0,
                    menu.min_y() + 4.0 + i as f32 * row_h,
                    (menu.width() - 8.0).max(0.0),
                    row_h,
                );
                scene.push_text(
                    GlyphRun::new(
                        command.label().to_string(),
                        Point::new(r.min_x() + 22.0, r.min_y() + (row_h - font.line_height) * 0.5),
                        r,
                        theme.widgets.menu_fg,
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
                if let Some(clipped) = r.intersect(&list_rect) {
                    overlay_targets.push(SettingsHitTarget::GearMenuItem {
                        key: key.clone(),
                        command,
                        rect: clipped,
                    });
                }
            }
        }
        overlay_targets.extend(targets);
        let targets = overlay_targets;
        *self.item_rows.write() = item_rows;

        theme.push_scrollbar(scene, list_rect, total_h, clamped_scroll);
        scene.pop_clip();
        *self.hit_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }

                let targets = self.hit_targets.read().clone();
                let mut matched_idx = None;
                for (idx, target) in targets.iter().enumerate() {
                    let rect = match target {
                        SettingsHitTarget::SearchBar(r)
                        | SettingsHitTarget::ScopeTab { rect: r, .. }
                        | SettingsHitTarget::OpenSettingsJson(r)
                        | SettingsHitTarget::Category { rect: r, .. }
                        | SettingsHitTarget::ToggleBool { rect: r, .. }
                        | SettingsHitTarget::EnumOption { rect: r, .. }
                        | SettingsHitTarget::TextInput { rect: r, .. }
                                | SettingsHitTarget::ArrayAddButton { rect: r, .. }
                        | SettingsHitTarget::ArrayItemInput { rect: r, .. }
                        | SettingsHitTarget::ArrayMoveUp { rect: r, .. }
                        | SettingsHitTarget::ArrayMoveDown { rect: r, .. }
                        | SettingsHitTarget::ArrayRemove { rect: r, .. }
                        | SettingsHitTarget::ObjectToggleTable { rect: r, .. }
                        | SettingsHitTarget::ObjectAddEntry { rect: r, .. }
                        | SettingsHitTarget::ObjectRemoveEntry { rect: r, .. }
                        | SettingsHitTarget::ObjectEntryValueInput { rect: r, .. }
                        | SettingsHitTarget::EnumDropdown { rect: r, .. }
                        | SettingsHitTarget::ItemGear { rect: r, .. }
                        | SettingsHitTarget::GearMenuItem { rect: r, .. } => r,
                    };
                    if rect.contains(mouse.position) {
                        matched_idx = Some(idx);
                        break;
                    }
                }

                // Commit active item input on blur (unless clicking the same input or its
                // gear menu's Reset Setting)
                if let SettingsFocus::ItemInput(active_key) = self.focus.clone() {
                    let same_or_reset = matched_idx.is_some_and(|i| match &targets[i] {
                        SettingsHitTarget::TextInput { key, .. } => key == &active_key,
                        SettingsHitTarget::GearMenuItem {
                            key,
                            command: SettingsGearCommand::ResetSetting,
                            ..
                        } => {
                            if key == &active_key {
                                self.editing_buffer.clear();
                            }
                            key == &active_key
                        }
                        _ => false,
                    });
                    if !same_or_reset {
                        self.commit_editing_buffer(&active_key);
                    }
                }

                // A click anywhere closes an open dropdown list or gear menu (after it acts).
                let had_dropdown = self.open_enum_dropdown.take();
                let had_gear = self.open_gear_menu.take();

                let Some(idx) = matched_idx else {
                    self.focus = SettingsFocus::None;
                    return EventResult::Consumed;
                };

                match &targets[idx] {
                    SettingsHitTarget::SearchBar(_) => {
                        self.focus = SettingsFocus::Search;
                    }
                    SettingsHitTarget::ScopeTab { scope, .. } => {
                        self.focus = SettingsFocus::None;
                        self.handle_action(SettingsUiAction::SetScope(scope.clone()));
                    }
                    SettingsHitTarget::OpenSettingsJson(_) => {
                        self.focus = SettingsFocus::None;
                        self.handle_action(SettingsUiAction::OpenSettingsJson);
                    }
                    SettingsHitTarget::Category { id, .. } => {
                        self.focus = SettingsFocus::None;
                        self.handle_action(SettingsUiAction::SelectCategory(id.clone()));
                    }
                    SettingsHitTarget::ToggleBool { key, .. } => {
                        self.focus = SettingsFocus::None;
                        let cur = self
                            .state
                            .all_items
                            .iter()
                            .find(|i| i.key == *key)
                            .and_then(|i| i.current_value.as_bool())
                            .unwrap_or(false);
                        self.handle_action(SettingsUiAction::ToggleBool(key.clone(), !cur));
                    }
                    SettingsHitTarget::EnumOption { key, value, .. } => {
                        self.focus = SettingsFocus::None;
                        self.handle_action(SettingsUiAction::SetString(
                            key.clone(),
                            value.clone(),
                        ));
                    }
                    SettingsHitTarget::EnumDropdown { key, .. } => {
                        self.focus = SettingsFocus::None;
                        if had_dropdown.as_deref() != Some(key.as_str()) {
                            self.open_enum_dropdown(key);
                        }
                    }
                    SettingsHitTarget::ItemGear { key, .. } => {
                        self.focus = SettingsFocus::None;
                        if had_gear.as_deref() != Some(key.as_str()) {
                            self.open_gear_menu = Some(key.clone());
                        }
                    }
                    SettingsHitTarget::GearMenuItem { key, command, .. } => {
                        self.focus = SettingsFocus::None;
                        self.run_gear_command(&key.clone(), *command);
                    }
                    SettingsHitTarget::TextInput { key, .. } => {
                        let initial = self
                            .state
                            .all_items
                            .iter()
                            .find(|i| i.key == *key)
                            .map(|i| format_value_for_input(&i.current_value))
                            .unwrap_or_default();
                        self.editing_buffer = initial;
                        self.focus = SettingsFocus::ItemInput(key.clone());
                    }
                    SettingsHitTarget::ArrayAddButton { key, .. } => {
                        self.editing_buffer.clear();
                        self.focus = SettingsFocus::ArrayItem {
                            key: key.clone(),
                            index: None,
                        };
                    }
                    SettingsHitTarget::ArrayItemInput { key, index, .. } => {
                        let items = self.current_string_array(key);
                        self.editing_buffer = items.get(*index).cloned().unwrap_or_default();
                        self.focus = SettingsFocus::ArrayItem {
                            key: key.clone(),
                            index: Some(*index),
                        };
                    }
                    SettingsHitTarget::ArrayMoveUp { key, index, .. } => {
                        self.array_move_item(key, *index, true);
                    }
                    SettingsHitTarget::ArrayMoveDown { key, index, .. } => {
                        self.array_move_item(key, *index, false);
                    }
                    SettingsHitTarget::ArrayRemove { key, index, .. } => {
                        self.array_remove_item(key, *index);
                    }
                    SettingsHitTarget::ObjectToggleTable { key, .. } => {
                        self.toggle_object_table(key);
                    }
                    SettingsHitTarget::ObjectAddEntry { key, .. } => {
                        self.object_new_key_buffer.clear();
                        self.object_new_val_buffer.clear();
                        self.focus = SettingsFocus::ObjectAddKey(key.clone());
                    }
                    SettingsHitTarget::ObjectRemoveEntry { key, entry_key, .. } => {
                        self.object_remove_entry(key, entry_key);
                    }
                    SettingsHitTarget::ObjectEntryValueInput { key, entry_key, .. } => {
                        let initial = self
                            .state
                            .all_items
                            .iter()
                            .find(|i| i.key == *key)
                            .and_then(|i| i.current_value.as_object())
                            .and_then(|m| m.get(entry_key))
                            .map(format_value_for_input)
                            .unwrap_or_default();
                        self.editing_buffer = initial;
                        self.focus = SettingsFocus::ObjectEntryValue {
                            key: key.clone(),
                            entry_key: entry_key.clone(),
                        };
                    }
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) if self.open_enum_dropdown.is_some() => {
                self.handle_enum_dropdown_key(key.key.clone())
            }
            InputEvent::KeyDown(key)
                if key.key == KeyCode::Escape && self.open_gear_menu.is_some() =>
            {
                self.open_gear_menu = None;
                EventResult::Consumed
            }
            InputEvent::MouseMove(mv) => {
                // The pointer moves the highlight of an open dropdown list, like VS Code.
                if let Some(open_key) = self.open_enum_dropdown.clone() {
                    let hovered_value = self.hit_targets.read().iter().find_map(|t| match t {
                        SettingsHitTarget::EnumOption { key, value, rect }
                            if *key == open_key && rect.contains(mv.position) =>
                        {
                            Some(value.clone())
                        }
                        _ => None,
                    });
                    if let Some(value) = hovered_value {
                        let index = self
                            .enum_options(&open_key)
                            .iter()
                            .position(|o| *o == value);
                        if index.is_some() && index != self.enum_highlight {
                            self.enum_highlight = index;
                            return EventResult::Consumed;
                        }
                    }
                }
                let next = self
                    .item_rows
                    .read()
                    .iter()
                    .find(|(_, r)| r.contains(mv.position))
                    .map(|(k, _)| k.clone());
                if next != self.hovered_item {
                    self.hovered_item = next;
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::KeyDown(key) => match self.focus.clone() {
                SettingsFocus::Search => match key.key {
                    KeyCode::Escape => {
                        self.handle_action(SettingsUiAction::Search(String::new()));
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        let mut q = self.state.search_query.clone();
                        q.pop();
                        self.handle_action(SettingsUiAction::Search(q));
                        EventResult::Consumed
                    }
                    _ => {
                        if let Some(ch) = key_event_to_char(key) {
                            let mut q = self.state.search_query.clone();
                            q.push(ch);
                            self.handle_action(SettingsUiAction::Search(q));
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                },
                SettingsFocus::ItemInput(active_key) => match key.key {
                    KeyCode::Enter => {
                        self.commit_editing_buffer(&active_key);
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        self.editing_buffer.clear();
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        self.editing_buffer.pop();
                        EventResult::Consumed
                    }
                    _ => {
                        if let Some(ch) = key_event_to_char(key) {
                            self.editing_buffer.push(ch);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                },
                SettingsFocus::ArrayItem {
                    key: active_key,
                    index,
                } => match key.key {
                    KeyCode::Enter => {
                        let buf = std::mem::take(&mut self.editing_buffer);
                        match index {
                            Some(i) => self.array_edit_item(&active_key, i, buf),
                            None => self.array_add_item(&active_key, buf),
                        }
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        self.editing_buffer.clear();
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        self.editing_buffer.pop();
                        EventResult::Consumed
                    }
                    _ => {
                        if let Some(ch) = key_event_to_char(key) {
                            self.editing_buffer.push(ch);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                },
                SettingsFocus::ObjectAddKey(active_key) => match key.key {
                    KeyCode::Tab | KeyCode::Enter => {
                        self.focus = SettingsFocus::ObjectAddValue(active_key);
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        self.object_new_key_buffer.clear();
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        self.object_new_key_buffer.pop();
                        EventResult::Consumed
                    }
                    _ => {
                        if let Some(ch) = key_event_to_char(key) {
                            self.object_new_key_buffer.push(ch);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                },
                SettingsFocus::ObjectAddValue(active_key) => match key.key {
                    KeyCode::Enter => {
                        let k = std::mem::take(&mut self.object_new_key_buffer);
                        let v_raw = std::mem::take(&mut self.object_new_val_buffer);
                        self.object_set_entry(&active_key, k, parse_object_table_value(&v_raw));
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        self.object_new_key_buffer.clear();
                        self.object_new_val_buffer.clear();
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        self.object_new_val_buffer.pop();
                        EventResult::Consumed
                    }
                    _ => {
                        if let Some(ch) = key_event_to_char(key) {
                            self.object_new_val_buffer.push(ch);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                },
                SettingsFocus::ObjectEntryValue {
                    key: active_key,
                    entry_key,
                } => match key.key {
                    KeyCode::Enter => {
                        let raw = std::mem::take(&mut self.editing_buffer);
                        self.object_set_entry(
                            &active_key,
                            entry_key,
                            parse_object_table_value(&raw),
                        );
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        self.editing_buffer.clear();
                        self.focus = SettingsFocus::None;
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        self.editing_buffer.pop();
                        EventResult::Consumed
                    }
                    _ => {
                        if let Some(ch) = key_event_to_char(key) {
                            self.editing_buffer.push(ch);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                },
                SettingsFocus::None => EventResult::Ignored,
            },
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.is_finite_positive()
                    || !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let (_, list_rect) = compute_list_layout(bounds);
                let font = self.last_font.read().clone();
                let total_h = self.compute_total_content_height(bounds, &font);
                let safe_total_h = if total_h.is_finite() { total_h } else { 0.0 };
                *self.last_content_height.write() = safe_total_h;
                let max_scroll = (safe_total_h - list_rect.height()).max(0.0);
                let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll.clamp(0.0, max_scroll);
                    return EventResult::Ignored;
                }
                let raw = safe_scroll - scroll.delta_y;
                self.scroll_top = if raw.is_nan() {
                    0.0
                } else {
                    raw.clamp(0.0, max_scroll)
                };
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::configuration::ConfigurationTarget;

    #[test]
    fn test_settings_ui_open_close() {
        let mut state = SettingsUiState::new();
        assert!(!state.is_open);
        state.open();
        assert!(state.is_open);
        state.close();
        assert!(!state.is_open);
    }

    #[test]
    fn test_settings_ui_search_font() {
        let mut state = SettingsUiState::new();
        state.apply_search("font");
        let filtered = state.get_filtered();
        assert!(!filtered.is_empty(), "should find font-related settings");
        for item in &filtered {
            let combined = format!("{} {} {}", item.key, item.title, item.description).to_lowercase();
            assert!(combined.contains("font"), "item '{}' should match 'font'", item.key);
        }
    }

    #[test]
    fn test_settings_ui_search_empty_shows_all() {
        let mut state = SettingsUiState::new();
        state.apply_search("font");
        state.apply_search("");
        assert_eq!(state.filtered_items.len(), state.all_items.len());
    }

    #[test]
    fn test_settings_ui_update_value() {
        let mut state = SettingsUiState::new();
        state.update_value("editor.fontSize", Value::from(16));
        let item = state.all_items.iter().find(|i| i.key == "editor.fontSize").unwrap();
        assert_eq!(item.current_value, Value::from(16));
    }

    #[test]
    fn test_settings_ui_reset_to_default() {
        let mut state = SettingsUiState::new();
        // Change font size
        state.update_value("editor.fontSize", Value::from(20));
        // Reset it
        state.reset_to_default("editor.fontSize");
        let item = state.all_items.iter().find(|i| i.key == "editor.fontSize").unwrap();
        assert_eq!(item.current_value, item.default_value);
        assert!(!state.pending_writes.contains_key("editor.fontSize"));
    }

    #[test]
    fn test_settings_ui_default_schema_count() {
        let schema = default_settings_schema();
        assert!(schema.len() >= 20, "expected ≥ 20 settings, got {}", schema.len());
    }

    #[test]
    fn test_settings_ui_categories_not_empty() {
        let cats = default_categories();
        assert!(!cats.is_empty());
        let labels: Vec<&str> = cats.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Commonly Used",
                "Text Editor",
                "Workbench",
                "Window",
                "Features",
                "Application",
                "Security",
                "Extensions"
            ]
        );
    }

    #[test]
    fn settings_toc_follows_vs_code_and_leaves_out_empty_groups() {
        let state = SettingsUiState::new();
        let nonempty = state.nonempty_categories();
        let top: Vec<String> = state
            .toc_rows(&nonempty)
            .into_iter()
            .map(|(_, label, _, _)| label)
            .collect();
        assert_eq!(
            top,
            vec![
                "All Settings",
                "Commonly Used",
                "Text Editor",
                "Workbench",
                "Window",
                "Features",
                "Application",
                "Security",
                "Extensions"
            ]
        );
        // Each setting lands where VS Code puts it.
        for (key, entry) in [
            ("editor.fontSize", Some("editor.font")),
            ("editor.tabSize", Some("editor")),
            ("files.autoSave", Some("editor.files")),
            ("workbench.colorTheme", Some("workbench.appearance")),
            ("workbench.sideBar.location", Some("workbench.appearance")),
            ("workbench.statusBar.visible", Some("workbench.appearance")),
            ("workbench.editor.enablePreview", Some("workbench.editor")),
            ("breadcrumbs.enabled", Some("workbench.breadcrumbs")),
            ("window.zoomLevel", Some("window")),
            ("terminal.integrated.fontSize", Some("features.terminal")),
            ("extensions.autoUpdate", Some("features.extensions")),
            ("http.proxy", Some("application.http")),
            ("security.workspace.trust.enabled", Some("security.workspace")),
            ("git.enableSmartCommit", None),
        ] {
            assert_eq!(toc_entry_for_key(key), entry, "{key}");
        }
        // An empty child is left out, and children show while their group is selected.
        let mut state = state;
        state.select_category("features.terminal");
        let features: Vec<String> = state
            .toc_rows(&nonempty)
            .into_iter()
            .filter(|(_, _, indent, _)| *indent > 12.0)
            .map(|(id, _, _, _)| id)
            .collect();
        assert_eq!(
            features,
            vec![
                "features.explorer",
                "features.search",
                "features.extensions",
                "features.terminal"
            ]
        );
        state.select_category("ext:git");
        assert_eq!(
            state.get_filtered().iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            vec!["git.enableSmartCommit"]
        );
        state.select_category("commonlyUsed");
        assert_eq!(state.get_filtered().len(), COMMONLY_USED.len());
    }

    #[test]
    fn new_settings_are_not_shown_as_modified_with_default_configuration() {
        let mut view = SettingsUiView::default().with_config(ConfigurationService::new());
        view.sync_from_config(&ConfigurationService::new());
        let modified: Vec<&str> = view
            .state
            .all_items
            .iter()
            .filter(|i| i.current_value != i.default_value)
            .map(|i| i.key.as_str())
            .collect();
        assert!(modified.is_empty(), "shown as modified: {modified:?}");
    }

    #[test]
    fn test_settings_ui_render_when_open() {
        let mut view = SettingsUiView::new(SettingsUiState::new());
        // Closed → empty
        assert!(view.render_lines().is_empty());
        view.handle_action(SettingsUiAction::Open);
        let lines = view.render_lines();
        assert!(!lines.is_empty(), "render should produce lines when open");
        assert!(lines.iter().any(|l| l.starts_with("item:")));
        assert!(lines.iter().any(|l| l.starts_with("category:")));
    }

    #[test]
    fn test_settings_ui_enum_type_word_wrap() {
        let schema = default_settings_schema();
        let wrap = schema.iter().find(|i| i.key == "editor.wordWrap").unwrap();
        match &wrap.value_type {
            SettingsValueType::Enum(opts) => {
                assert!(opts.contains(&"on".to_owned()));
                assert!(opts.contains(&"off".to_owned()));
                assert!(opts.contains(&"wordWrapColumn".to_owned()));
            }
            other => panic!("Expected Enum, got {:?}", other),
        }
    }

    #[test]
    fn test_settings_ui_toggle_bool_action() {
        let mut view = SettingsUiView::new(SettingsUiState::new());
        view.handle_action(SettingsUiAction::ToggleBool("editor.formatOnSave".into(), true));
        let item = view.state.all_items.iter().find(|i| i.key == "editor.formatOnSave").unwrap();
        assert_eq!(item.current_value, Value::Bool(true));
    }

    #[test]
    fn test_settings_ui_set_string_action() {
        let mut view = SettingsUiView::new(SettingsUiState::new());
        view.handle_action(SettingsUiAction::SetString(
            "workbench.colorTheme".into(),
            "Monokai".into(),
        ));
        let item = view.state.all_items.iter().find(|i| i.key == "workbench.colorTheme").unwrap();
        assert_eq!(item.current_value, Value::String("Monokai".into()));
    }

    #[test]
    fn test_settings_ui_set_number_action() {
        let mut view = SettingsUiView::new(SettingsUiState::new());
        view.handle_action(SettingsUiAction::SetNumber("window.zoomLevel".into(), 2.0));
        let item = view.state.all_items.iter().find(|i| i.key == "window.zoomLevel").unwrap();
        assert_eq!(item.current_value, Value::from(2i64));
    }

    #[test]
    fn test_settings_ui_pending_writes_tracking() {
        let mut state = SettingsUiState::new();
        state.update_value("editor.fontSize", Value::from(18));
        assert!(state.pending_writes.contains_key("editor.fontSize"));
        state.reset_to_default("editor.fontSize");
        assert!(!state.pending_writes.contains_key("editor.fontSize"));
    }

    #[test]
    fn test_settings_ui_category_and_search_filtering() {
        let mut view = SettingsUiView::default();

        // Top-level group: Text Editor (its own editor.* settings and its children, Files included)
        view.handle_action(SettingsUiAction::SelectCategory("editor".into()));
        let editor_items: Vec<_> = view
            .state
            .get_filtered()
            .into_iter()
            .map(|i| i.key.as_str())
            .collect();
        assert_eq!(editor_items.len(), 28);
        assert!(editor_items.contains(&"editor.fontSize"));
        assert!(editor_items.contains(&"files.autoSave"));

        // Combined category + search
        view.handle_action(SettingsUiAction::Search("format".into()));
        let editor_format: Vec<_> = view
            .state
            .get_filtered()
            .into_iter()
            .map(|i| i.key.as_str())
            .collect();
        assert_eq!(
            editor_format,
            vec!["editor.formatOnSave", "editor.formatOnPaste"]
        );

        // Clear search while category remains selected
        view.handle_action(SettingsUiAction::Search(String::new()));
        assert_eq!(view.state.get_filtered().len(), 28);

        // Nested categories
        view.handle_action(SettingsUiAction::SelectCategory("editor.font".into()));
        assert_eq!(
            view.state
                .get_filtered()
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec![
                "editor.fontFamily",
                "editor.fontSize",
                "editor.fontWeight",
                "editor.fontLigatures"
            ]
        );

        view.handle_action(SettingsUiAction::SelectCategory("editor.cursor".into()));
        assert_eq!(
            view.state
                .get_filtered()
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec!["editor.cursorStyle", "editor.cursorBlinking"]
        );

        view.handle_action(SettingsUiAction::SelectCategory("editor.minimap".into()));
        assert_eq!(
            view.state
                .get_filtered()
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec!["editor.minimap.enabled"]
        );

        view.handle_action(SettingsUiAction::SelectCategory("editor.formatting".into()));
        assert_eq!(
            view.state
                .get_filtered()
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec!["editor.formatOnSave", "editor.formatOnPaste"]
        );

        view.handle_action(SettingsUiAction::SelectCategory(
            "workbench.appearance".into(),
        ));
        assert_eq!(
            view.state
                .get_filtered()
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec![
                "workbench.colorTheme",
                "workbench.iconTheme",
                "workbench.sideBar.location",
                "workbench.statusBar.visible",
                "workbench.preferredHighContrastColorTheme",
                "workbench.preferredHighContrastLightColorTheme",
                "workbench.preferredDarkColorTheme",
                "workbench.preferredLightColorTheme",
                "workbench.colorCustomizations",
                "workbench.activityBar.location",
            ]
        );

        view.handle_action(SettingsUiAction::SelectCategory("workbench.editor".into()));
        assert_eq!(
            view.state
                .get_filtered()
                .iter()
                .map(|i| i.key.as_str())
                .collect::<Vec<_>>(),
            vec![
                "workbench.editor.enablePreview",
                "workbench.editor.labelFormat",
                "workbench.editor.wrapTabs"
            ]
        );

        // "all" / "" returns all items
        view.handle_action(SettingsUiAction::SelectCategory("all".into()));
        assert_eq!(view.state.get_filtered().len(), view.state.all_items.len());
    }

    #[test]
    fn test_settings_ui_gpui_view_render_and_interactions() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{MouseEvent, ScrollEvent};

        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Search settings..."));
        assert!(scene.contains_text("All Settings"));
        assert!(scene.contains_text("Font Size"));
        assert!(!scene.contains_text("Reset"));

        // 1. Click Search bar and type "minimap"
        let search_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::SearchBar(r) => Some(*r),
                _ => None,
            })
            .unwrap();
        let res = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(search_rect.min_x() + 10.0, search_rect.min_y() + 10.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.focus, SettingsFocus::Search);

        for ch in "minimap".chars() {
            let res = view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
            assert_eq!(res, EventResult::Consumed);
        }
        assert_eq!(view.state.search_query, "minimap");
        assert_eq!(view.state.get_filtered().len(), 1);

        // Render filtered view -> click bool toggle for editor.minimap.enabled
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        assert!(!scene2.contains_text("[x]"));
        let check = rustcode_platform::render::codicon("check").unwrap().to_string();
        assert!(scene2.contains_text(&check));

        let toggle_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::ToggleBool { key, rect } if key == "editor.minimap.enabled" => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(toggle_rect.min_x() + 5.0, toggle_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "editor.minimap.enabled")
                .unwrap()
                .current_value,
            Value::Bool(false)
        );

        // Modified view: no separate Reset button (VS Code has none); the gear menu resets.
        let mut scene3 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene3);
        assert!(!scene3.contains_text("Reset"));
        assert!(!scene3.contains_text("[ ]"));
        assert!(!scene3.contains_text(&check));

        view.open_gear_menu = Some("editor.minimap.enabled".to_string());
        let mut scene4 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene4);
        assert!(scene4.contains_text("Reset Setting"));
        let reset_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::GearMenuItem {
                    key,
                    command: SettingsGearCommand::ResetSetting,
                    rect,
                } if key == "editor.minimap.enabled" => Some(*rect),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(reset_rect.min_x() + 5.0, reset_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "editor.minimap.enabled")
                .unwrap()
                .current_value,
            Value::Bool(true)
        );

        // Focus search & Escape clears search
        view.focus = SettingsFocus::Search;
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(view.state.search_query.is_empty());

        // Click group "Workbench", which shows its children, then "Appearance", then click
        // enum option "right"
        let category_rect = |view: &SettingsUiView, wanted: &str| {
            view.hit_targets.read().iter().find_map(|t| match t {
                SettingsHitTarget::Category { id, rect } if id == wanted => Some(*rect),
                _ => None,
            })
        };
        let mut scene4 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene4);
        assert!(
            category_rect(&view, "workbench.appearance").is_none(),
            "children stay folded until their group is selected"
        );
        let workbench_rect = category_rect(&view, "workbench").unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(workbench_rect.min_x() + 5.0, workbench_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.state.selected_category, "workbench");
        let mut scene4b = Scene::new();
        view.render(bounds, &theme, &font, &mut scene4b);
        let layout_cat_rect = category_rect(&view, "workbench.appearance").unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(layout_cat_rect.min_x() + 5.0, layout_cat_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.state.selected_category, "workbench.appearance");

        let mut scene5 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene5);
        // Enum settings are dropdowns: open the list first.
        let side_bar_dropdown = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::EnumDropdown { key, rect } if key == "workbench.sideBar.location" => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(side_bar_dropdown.min_x() + 4.0, side_bar_dropdown.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        view.render(bounds, &theme, &font, &mut Scene::new());
        let right_enum_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::EnumOption { key, value, rect }
                    if key == "workbench.sideBar.location" && value == "right" =>
                {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(right_enum_rect.min_x() + 4.0, right_enum_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "workbench.sideBar.location")
                .unwrap()
                .current_value,
            Value::String("right".into())
        );

        // Reset to All Settings and test ScrollWheel clamping (-delta_y scrolls down)
        view.handle_action(SettingsUiAction::SelectCategory(String::new()));
        let mut scene6 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene6);
        let total_h = *view.last_content_height.read();
        let max_scroll = (total_h - (bounds.height() - 40.0)).max(0.0);
        assert!(max_scroll > 0.0);

        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(400.0, 200.0), 0.0, -99999.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, max_scroll);

        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(400.0, 200.0), 0.0, 99999.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, 0.0);
    }

    #[test]
    fn test_settings_ui_text_number_object_editing_and_config_sync() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::MouseEvent;

        let config = ConfigurationService::new();
        config
            .update("editor.fontSize", Value::from(18), ConfigurationTarget::User)
            .unwrap();

        let mut view = SettingsUiView::default().with_config(config.clone());
        assert_eq!(
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "editor.fontSize")
                .unwrap()
                .current_value,
            Value::from(18)
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 5000.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // 1. Edit Number ("editor.fontSize") -> backspace twice, type "24", press Enter
        let font_input = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::TextInput { key, rect } if key == "editor.fontSize" => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(font_input.min_x() + 5.0, font_input.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.focus,
            SettingsFocus::ItemInput("editor.fontSize".into())
        );
        assert_eq!(view.editing_buffer, "18");

        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        for ch in "24".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.focus, SettingsFocus::None);
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(24));
        assert!(!view.state.pending_writes.contains_key("editor.fontSize"));

        // 2. Edit String ("workbench.colorTheme") and commit on blur (clicking SearchBar)
        let theme_input = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::TextInput { key, rect } if key == "workbench.colorTheme" => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        let search_rect = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::SearchBar(r) => Some(*r),
                _ => None,
            })
            .unwrap();

        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(theme_input.min_x() + 5.0, theme_input.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        while !view.editing_buffer.is_empty() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
                bounds,
            );
        }
        for ch in "Light+".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        // Blur commit by clicking search bar
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(search_rect.min_x() + 5.0, search_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            config.get::<String>("workbench.colorTheme"),
            Some("Light+".into())
        );

        // 3. Edit Object ("search.exclude") via keyboard + Enter
        let search_excl_input = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::TextInput { key, rect } if key == "search.exclude" => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    search_excl_input.min_x() + 5.0,
                    search_excl_input.min_y() + 5.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        view.editing_buffer = r#"{"**/dist": true}"#.to_string();
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        let excl = config.get_value("search.exclude").unwrap();
        assert_eq!(
            excl,
            serde_json::json!({
                "**/dist": true,
                "**/node_modules": true,
                "**/bower_components": true,
                "**/*.code-search": true
            })
        );
        assert_eq!(
            config.inspect("search.exclude", None).global_value,
            Some(serde_json::json!({ "**/dist": true }))
        );
        let item_excl = view
            .state
            .all_items
            .iter()
            .find(|i| i.key == "search.exclude")
            .unwrap()
            .current_value
            .clone();
        assert_eq!(item_excl, excl);

        // 4. Escape cancels edit without changing config
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(font_input.min_x() + 5.0, font_input.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        view.editing_buffer = "99".to_string();
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(24));

        // 5. ResetToDefault syncs reset back to ConfigurationService
        view.handle_action(SettingsUiAction::ResetToDefault("editor.fontSize".into()));
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(14));
    }

    #[test]
    fn test_settings_ui_object_replacement_survives_reopen_and_reset() {
        use rustcode_platform::keybindings::Modifiers;

        let config = ConfigurationService::new();
        let mut view = SettingsUiView::default().with_config(config.clone());
        view.handle_action(SettingsUiAction::Open);

        view.focus = SettingsFocus::ItemInput("search.exclude".into());
        view.editing_buffer = r#"{"**/dist": true}"#.to_string();
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );

        let expected = serde_json::json!({
            "**/dist": true,
            "**/node_modules": true,
            "**/bower_components": true,
                "**/*.code-search": true
        });
        assert_eq!(config.get_value("search.exclude"), Some(expected.clone()));
        assert_eq!(
            config.inspect("search.exclude", None).global_value,
            Some(serde_json::json!({ "**/dist": true }))
        );
        assert_eq!(
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "search.exclude")
                .unwrap()
                .current_value,
            expected
        );

        // Reopening a fresh SettingsUiView (or dispatching Open) preserves the exact replacement
        let mut reopened = SettingsUiView::default().with_config(config.clone());
        reopened.handle_action(SettingsUiAction::Open);
        assert_eq!(
            reopened
                .state
                .all_items
                .iter()
                .find(|i| i.key == "search.exclude")
                .unwrap()
                .current_value,
            expected
        );

        // Resetting restores the defaults cleanly
        reopened.handle_action(SettingsUiAction::ResetToDefault("search.exclude".into()));
        let defaults = serde_json::json!({
                "**/node_modules": true,
                "**/bower_components": true,
                "**/*.code-search": true
            });
        assert_eq!(config.get_value("search.exclude"), Some(defaults.clone()));
        assert_eq!(config.inspect("search.exclude", None).global_value, None);
        assert_eq!(
            reopened
                .state
                .all_items
                .iter()
                .find(|i| i.key == "search.exclude")
                .unwrap()
                .current_value,
            defaults
        );
    }

    #[test]
    fn test_settings_ui_clipped_hit_targets_when_scrolled_and_offset() {
        use rustcode_platform::render::MouseEvent;

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for origin in [(0.0, 0.0), (50.0, 30.0)] {
            let bounds = Rect::from_xywh(origin.0, origin.1, 1000.0, 700.0);
            let (sidebar_rect, list_rect) = compute_list_layout(bounds);

            let mut view = SettingsUiView::default();
            view.handle_action(SettingsUiAction::Open);
            view.scroll_top = 55.0;

            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);

            for target in view.hit_targets.read().iter() {
                match target {
                    SettingsHitTarget::SearchBar(r)
                    | SettingsHitTarget::ScopeTab { rect: r, .. }
                    | SettingsHitTarget::OpenSettingsJson(r) => {
                        assert!(r.min_x() >= bounds.min_x() && r.max_x() <= bounds.max_x());
                        assert!(r.min_y() >= bounds.min_y() && r.max_y() <= bounds.max_y());
                    }
                    SettingsHitTarget::Category { rect: r, .. } => {
                        assert!(r.min_x() >= sidebar_rect.min_x() && r.max_x() <= sidebar_rect.max_x());
                        assert!(r.min_y() >= sidebar_rect.min_y() && r.max_y() <= sidebar_rect.max_y());
                    }
                    SettingsHitTarget::ToggleBool { rect: r, .. }
                    | SettingsHitTarget::EnumOption { rect: r, .. }
                    | SettingsHitTarget::TextInput { rect: r, .. }
                        | SettingsHitTarget::ArrayAddButton { rect: r, .. }
                    | SettingsHitTarget::ArrayItemInput { rect: r, .. }
                    | SettingsHitTarget::ArrayMoveUp { rect: r, .. }
                    | SettingsHitTarget::ArrayMoveDown { rect: r, .. }
                    | SettingsHitTarget::ArrayRemove { rect: r, .. }
                    | SettingsHitTarget::ObjectToggleTable { rect: r, .. }
                    | SettingsHitTarget::ObjectAddEntry { rect: r, .. }
                    | SettingsHitTarget::ObjectRemoveEntry { rect: r, .. }
                    | SettingsHitTarget::ObjectEntryValueInput { rect: r, .. }
                    | SettingsHitTarget::EnumDropdown { rect: r, .. }
                    | SettingsHitTarget::ItemGear { rect: r, .. }
                    | SettingsHitTarget::GearMenuItem { rect: r, .. } => {
                        assert!(
                            r.min_x() >= list_rect.min_x() && r.max_x() <= list_rect.max_x(),
                            "target {:?} overflowed horizontally: list_rect={:?}",
                            target,
                            list_rect
                        );
                        assert!(
                            r.min_y() >= list_rect.min_y() && r.max_y() <= list_rect.max_y(),
                            "target {:?} leaked vertically: list_rect={:?}",
                            target,
                            list_rect
                        );
                    }
                }
            }

            // Clicking in search bar padding (y = origin.1 + 36.0) must NOT hit scrolled-off editor.fontSize
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(origin.0 + 260.0, origin.1 + 36.0),
                    MouseButton::Left,
                )),
                bounds,
            );
            assert_eq!(view.focus, SettingsFocus::None);
        }
    }

    /// Hand-test note P8: enum settings are dropdowns; their list stays inside narrow bounds.
    #[test]
    fn test_settings_ui_enum_dropdown_opens_picks_and_closes_within_narrow_bounds() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::MouseEvent;

        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 260.0);
        let (_, list_rect) = compute_list_layout(bounds);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);
        view.handle_action(SettingsUiAction::SelectCategory("editor.cursor".into()));
        let click = |view: &mut SettingsUiView, r: Rect| {
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new((r.min_x() + r.max_x()) * 0.5, (r.min_y() + r.max_y()) * 0.5),
                    MouseButton::Left,
                )),
                bounds,
            );
        };
        let enum_options = |view: &SettingsUiView| -> Vec<(String, Rect)> {
            view.hit_targets
                .read()
                .iter()
                .filter_map(|t| match t {
                    SettingsHitTarget::EnumOption { key, value, rect }
                        if key == "editor.cursorStyle" =>
                    {
                        Some((value.clone(), *rect))
                    }
                    _ => None,
                })
                .collect()
        };

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        // Closed: one dropdown box, no option buttons.
        assert!(enum_options(&view).is_empty());
        let dropdown = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::EnumDropdown { key, rect } if key == "editor.cursorStyle" => {
                    Some(*rect)
                }
                _ => None,
            })
            .expect("cursor style dropdown");
        assert!(dropdown.max_x() <= bounds.max_x());
        assert!(scene.contains_text("line"));

        click(&mut view, dropdown);
        assert_eq!(view.open_enum_dropdown.as_deref(), Some("editor.cursorStyle"));
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let options = enum_options(&view);
        assert_eq!(options.len(), 6);
        for (val, rect) in &options {
            assert!(
                rect.min_x() >= list_rect.min_x() && rect.max_x() <= bounds.max_x(),
                "option '{val}' overflowed: {rect:?}"
            );
            assert!(rect.min_y() >= list_rect.min_y() && rect.max_y() <= bounds.max_y());
        }
        let outline = options.iter().find(|(v, _)| v == "block-outline").unwrap().1;
        click(&mut view, outline);
        assert_eq!(view.open_enum_dropdown, None);
        assert_eq!(
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "editor.cursorStyle")
                .unwrap()
                .current_value,
            Value::String("block-outline".into())
        );

        // Escape closes an open list without changing the value.
        click(&mut view, dropdown);
        assert!(view.open_enum_dropdown.is_some());
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.open_enum_dropdown, None);
    }

    /// Hand-test note P8: titles read `Editor: Font Size`; the raw ID moved to the gear menu.
    #[test]
    fn test_settings_ui_titles_and_gear_menu_copy_setting_id() {
        use rustcode_platform::render::{MouseEvent, MouseMoveEvent};

        assert_eq!(
            setting_display_title("editor.fontSize", "Font Size"),
            ("Editor: ".to_string(), "Font Size".to_string())
        );
        assert_eq!(
            setting_display_title("editor.minimap.enabled", "enabled"),
            ("Editor › Minimap: ".to_string(), "Enabled".to_string())
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);
        view.handle_action(SettingsUiAction::Search("editor.fontSize".into()));
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Editor: "));
        assert!(scene.contains_text("Font Size"));
        assert!(!scene.contains_text("(editor.fontSize)"));

        // Hovering the row shows its gear; the gear menu copies the setting ID.
        let row = view.item_rows.read()[0].1;
        let moved = view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(row.min_x() + 50.0, row.min_y() + 10.0),
            }),
            bounds,
        );
        assert_eq!(moved, EventResult::Consumed);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let gear = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::ItemGear { rect, .. } => Some(*rect),
                _ => None,
            })
            .expect("gear on hovered row");
        let gear_icon = rustcode_platform::render::codicon("gear").unwrap().to_string();
        assert!(scene.glyph_runs().iter().any(|r| r.text == gear_icon));
        let press = |view: &mut SettingsUiView, r: Rect| {
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(r.min_x() + 4.0, r.min_y() + 4.0),
                    MouseButton::Left,
                )),
                bounds,
            );
        };
        press(&mut view, gear);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Copy Setting ID"));
        let copy = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::GearMenuItem {
                    command: SettingsGearCommand::CopySettingId,
                    rect,
                    ..
                } => Some(*rect),
                _ => None,
            })
            .expect("Copy Setting ID entry");
        press(&mut view, copy);
        assert_eq!(view.pending_clipboard_text.as_deref(), Some("editor.fontSize"));
        assert_eq!(view.open_gear_menu, None);
    }

    /// Hand-test note P8: the gear sits in the gutter left of the title, like VS Code.
    #[test]
    fn test_settings_ui_gear_sits_left_of_the_title() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);
        view.handle_action(SettingsUiAction::Search("editor.fontSize".into()));
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        view.hovered_item = Some(view.item_rows.read()[0].0.clone());
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let row = view.item_rows.read()[0].1;
        let gear = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::ItemGear { rect, .. } => Some(*rect),
                _ => None,
            })
            .expect("gear on hovered row");
        let title = scene
            .glyph_runs()
            .iter()
            .find(|r| r.text == "Editor: ")
            .expect("title prefix")
            .origin;
        assert!(gear.max_x() <= title.x, "gear {gear:?} not left of title at {}", title.x);
        assert!((gear.min_x() - row.min_x()).abs() < 0.5);
        assert!(gear.min_y() <= title.y && gear.max_y() >= title.y + font.line_height * 0.5);
    }

    /// Hand-test note P8: arrow keys move the dropdown highlight, Enter picks it, and the
    /// highlighted option's description shows under the list.
    #[test]
    fn test_settings_ui_enum_dropdown_keyboard_and_option_description() {
        use rustcode_platform::keybindings::Modifiers;

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);
        view.handle_action(SettingsUiAction::Search("editor.cursorStyle".into()));
        let item = view
            .state
            .all_items
            .iter_mut()
            .find(|i| i.key == "editor.cursorStyle")
            .unwrap();
        let SettingsValueType::Enum(opts) = item.value_type.clone() else {
            panic!("cursorStyle is an enum");
        };
        item.enum_descriptions = opts.iter().map(|o| format!("Cursor {o}.")).collect();
        let current = item.current_value.as_str().unwrap().to_string();
        let start = opts.iter().position(|o| *o == current).unwrap();
        let key = |view: &mut SettingsUiView, code: KeyCode| {
            view.handle_event(&InputEvent::KeyDown(KeyEvent::new(code, Modifiers::none())), bounds)
        };

        view.open_enum_dropdown("editor.cursorStyle");
        assert_eq!(view.enum_highlight, Some(start), "opens on the current value");
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text(&format!("Cursor {current}.")));

        assert_eq!(key(&mut view, KeyCode::ArrowDown), EventResult::Consumed);
        assert_eq!(view.enum_highlight, Some(start + 1));
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text(&format!("Cursor {}.", opts[start + 1])));
        assert!(!scene.contains_text(&format!("Cursor {current}.")));

        key(&mut view, KeyCode::End);
        assert_eq!(view.enum_highlight, Some(opts.len() - 1));
        key(&mut view, KeyCode::ArrowDown);
        assert_eq!(view.enum_highlight, Some(opts.len() - 1), "stops at the last option");
        key(&mut view, KeyCode::Home);
        assert_eq!(view.enum_highlight, Some(0));
        key(&mut view, KeyCode::ArrowUp);
        assert_eq!(view.enum_highlight, Some(0));
        key(&mut view, KeyCode::ArrowDown);
        assert_eq!(key(&mut view, KeyCode::Enter), EventResult::Consumed);
        assert_eq!(view.open_enum_dropdown, None);
        let value = |view: &SettingsUiView| {
            view.state
                .all_items
                .iter()
                .find(|i| i.key == "editor.cursorStyle")
                .unwrap()
                .current_value
                .clone()
        };
        assert_eq!(value(&view), Value::String(opts[1].clone()));

        // Escape closes without picking.
        view.open_enum_dropdown("editor.cursorStyle");
        key(&mut view, KeyCode::End);
        key(&mut view, KeyCode::Escape);
        assert_eq!(view.open_enum_dropdown, None);
        assert_eq!(value(&view), Value::String(opts[1].clone()));
    }

    /// Hand-test note P8: check box settings keep the same gap under their title as others.
    #[test]
    fn test_settings_ui_bool_rows_use_the_same_title_gap() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);
        view.handle_action(SettingsUiAction::Search("minimap".into()));
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let row = view.item_rows.read()[0].1;
        let toggle = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::ToggleBool { rect, .. } => Some(*rect),
                _ => None,
            })
            .expect("check box");
        let title_bottom = row.min_y() + ITEM_TITLE_Y + font.line_height;
        assert!(toggle.min_y() >= title_bottom, "check box touches its title");
        // No large empty band under the check box line.
        assert!(row.max_y() - toggle.max_y() <= 20.0);
    }

    #[test]
    fn test_settings_ui_scroll_wheel_clamps_after_filter_before_render() {
        use rustcode_platform::render::ScrollEvent;

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);

        // Initial render populates last_content_height for all items
        let (_, list_rect) = compute_list_layout(bounds);
        let height_of = |view: &SettingsUiView| -> f32 {
            view.state
                .get_filtered()
                .iter()
                .map(|i| view.item_height_for(i, list_rect.width(), &font))
                .sum()
        };
        let expected_total = height_of(&view);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert_eq!(*view.last_content_height.read(), expected_total);

        // Filter down to 1 item and scroll BEFORE calling render() again
        view.handle_action(SettingsUiAction::Search("minimap".into()));
        assert_eq!(view.state.get_filtered().len(), 1);

        let res = view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(500.0, 300.0), 0.0, -10000.0)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.scroll_top, 0.0);

        // Also verify SelectCategory("editor") clamps to editor item count before render()
        view.handle_action(SettingsUiAction::Search(String::new()));
        view.handle_action(SettingsUiAction::SelectCategory("editor".into()));
        let editor_h = height_of(&view);
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(500.0, 300.0), 0.0, -10000.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, editor_h - 660.0);
    }

    #[test]
    fn test_settings_ui_non_finite_bounds_and_nan_scrollwheel_no_poison() {
        use rustcode_platform::render::{ScrollEvent, Size};

        let mut view = SettingsUiView::default();
        view.handle_action(SettingsUiAction::Open);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(f32::NAN, 600.0)),
            Rect::new(Point::new(f32::NAN, f32::NAN), Size::new(800.0, 600.0)),
            Rect::from_xywh(0.0, 0.0, 800.0, f32::INFINITY),
        ] {
            let mut scene = Scene::new();
            view.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.nodes().is_empty());
        }

        let valid_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let mut init_scene = Scene::new();
        view.render(valid_bounds, &theme, &font, &mut init_scene);
        assert!(init_scene.contains_text("Font Size"));

        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(400.0, 300.0), 0.0, f32::NAN)),
            valid_bounds,
        );
        assert!(view.scroll_top.is_finite());

        let mut after_scene = Scene::new();
        view.render(valid_bounds, &theme, &font, &mut after_scene);
        assert!(after_scene.contains_text("Font Size"));
    }

    #[test]
    fn test_settings_ui_flushes_pending_writes_preserving_jsonc_comments() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_settings_ui_flush_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            "{\n  // Keep my comment\n  \"editor.fontSize\": 14, // inline\n  \"editor.wordWrap\": \"off\"\n}\n",
        )
        .unwrap();

        let config = ConfigurationService::new();
        config.load_user_settings_from_disk(&path).unwrap();

        let mut view = SettingsUiView::default().with_config(config.clone());
        view.handle_action(SettingsUiAction::Open);
        view.handle_action(SettingsUiAction::SetNumber("editor.fontSize".into(), 20.0));
        view.handle_action(SettingsUiAction::ToggleBool(
            "editor.minimap.enabled".into(),
            false,
        ));
        assert!(view.has_pending_writes());

        let flushed = view.flush_pending_writes(&path).unwrap();
        assert_eq!(flushed, 2);
        assert!(!view.has_pending_writes());

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("// Keep my comment"));
        assert!(raw.contains("// inline"));
        let reloaded = ConfigurationService::new();
        reloaded.load_user_settings_from_disk(&path).unwrap();
        assert_eq!(reloaded.get::<u32>("editor.fontSize"), Some(20));
        assert_eq!(reloaded.get::<bool>("editor.minimap.enabled"), Some(false));

        // Reset removes the key on disk while preserving comments
        view.handle_action(SettingsUiAction::ResetToDefault("editor.fontSize".into()));
        assert_eq!(view.flush_pending_writes(&path).unwrap(), 1);
        let raw_after_reset = std::fs::read_to_string(&path).unwrap();
        assert!(raw_after_reset.contains("// Keep my comment"));
        let reloaded2 = ConfigurationService::new();
        reloaded2.load_user_settings_from_disk(&path).unwrap();
        assert_eq!(reloaded2.get::<u32>("editor.fontSize"), Some(14));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_settings_ui_scopes_lang_overrides_filters_rich_editors_and_restricted_mode() {
        use rustcode_platform::render::MouseEvent;

        let dir = std::env::temp_dir().join(format!(
            "rustcode_settings_m53_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(dir.join(".vscode")).unwrap();
        let user_path = dir.join("user_settings.json");
        let ws_path = dir.join(".vscode/settings.json");
        std::fs::write(&user_path, "{\n  // User comment\n  \"editor.tabSize\": 4\n}\n").unwrap();
        std::fs::write(&ws_path, "{\n  // Workspace comment\n}\n").unwrap();

        let cfg = ConfigurationService::new();
        cfg.load_user_settings_from_disk(&user_path).unwrap();
        cfg.load_workspace_settings_from_disk(&ws_path).unwrap();

        let mut view = SettingsUiView::default()
            .with_config(cfg.clone())
            .with_settings_path(user_path.clone())
            .with_workspace_settings_path(ws_path.clone());
        view.set_workspace_folders(vec![("App".to_string(), dir.clone())]);

        // 1. Register extension-contributed schema with Array, Color, Deprecated, Restricted, and tags
        let ext_schema = serde_json::json!({
            "title": "Rust Analyzer",
            "properties": {
                "rust-analyzer.check.extraArgs": {
                    "type": "array",
                    "default": ["--all-targets"],
                    "description": "Extra cargo check arguments."
                },
                "rust-analyzer.inlayHints.color": {
                    "type": "string",
                    "format": "color-hex",
                    "default": "#88aaff",
                    "description": "Inlay hint color.",
                    "tags": ["usesOnlineServices"]
                },
                "rust-analyzer.legacyMode": {
                    "type": "boolean",
                    "default": false,
                    "deprecationMessage": "Use rust-analyzer.check.command instead."
                },
                "rust-analyzer.server.path": {
                    "type": "string",
                    "default": "rust-analyzer",
                    "restricted": true,
                    "description": "Path to rust-analyzer binary."
                },
                "rust-analyzer.maxJobs": {
                    "type": "integer",
                    "default": 4,
                    "minimum": 1,
                    "maximum": 32,
                    "description": "Max parallel jobs."
                }
            }
        });
        view.register_extension_configuration_schema(
            Some("rust-lang.rust-analyzer"),
            "Rust Analyzer",
            &ext_schema,
        );
        view.handle_action(SettingsUiAction::Open);

        // 2. Test full VS Code search filters: @ext:, @id:, @tag:deprecated, @tag:usesOnlineServices, @feature:, @modified
        view.handle_action(SettingsUiAction::Search("@ext:rust-lang.rust-analyzer".into()));
        assert_eq!(view.state.get_filtered().len(), 5);

        view.handle_action(SettingsUiAction::Search("@id:editor.fontSize".into()));
        assert_eq!(view.state.get_filtered().len(), 1);
        assert_eq!(view.state.get_filtered()[0].key, "editor.fontSize");

        view.handle_action(SettingsUiAction::Search("@tag:deprecated".into()));
        assert!(view
            .state
            .get_filtered()
            .iter()
            .any(|i| i.key == "rust-analyzer.legacyMode"));

        view.handle_action(SettingsUiAction::Search("@tag:usesOnlineServices".into()));
        assert_eq!(view.state.get_filtered().len(), 1);
        assert_eq!(view.state.get_filtered()[0].key, "rust-analyzer.inlayHints.color");

        view.handle_action(SettingsUiAction::Search("@feature:search".into()));
        assert!(view
            .state
            .get_filtered()
            .iter()
            .all(|i| i.key.starts_with("search.")));

        // 3. Array list editor: add, reorder, edit, remove
        view.handle_action(SettingsUiAction::Search(String::new()));
        view.array_add_item("rust-analyzer.check.extraArgs", "--locked".into());
        view.array_move_item("rust-analyzer.check.extraArgs", 1, true);
        assert_eq!(
            cfg.get_value("rust-analyzer.check.extraArgs"),
            Some(serde_json::json!(["--locked", "--all-targets"]))
        );
        view.array_edit_item("rust-analyzer.check.extraArgs", 0, "--offline".into());
        view.array_remove_item("rust-analyzer.check.extraArgs", 1);
        assert_eq!(
            cfg.get_value("rust-analyzer.check.extraArgs"),
            Some(serde_json::json!(["--offline"]))
        );

        // 4. Object key-value table editor: add, edit, remove
        view.toggle_object_table("search.exclude");
        view.object_set_entry("search.exclude", "**/cache".into(), Value::Bool(true));
        assert_eq!(
            cfg.get_value("search.exclude")
                .and_then(|v| v.get("**/cache").cloned()),
            Some(Value::Bool(true))
        );
        view.object_remove_entry("search.exclude", "**/cache");

        // 5. Color hex validation & Number/Integer range validation
        view.handle_action(SettingsUiAction::SetString(
            "rust-analyzer.inlayHints.color".into(),
            "not-a-color".into(),
        ));
        assert!(view
            .validation_errors
            .contains_key("rust-analyzer.inlayHints.color"));
        view.handle_action(SettingsUiAction::SetString(
            "rust-analyzer.inlayHints.color".into(),
            "#ff5500".into(),
        ));
        assert!(!view
            .validation_errors
            .contains_key("rust-analyzer.inlayHints.color"));

        view.handle_action(SettingsUiAction::SetNumber("rust-analyzer.maxJobs".into(), 99.0));
        assert!(view.validation_errors.contains_key("rust-analyzer.maxJobs"));
        view.handle_action(SettingsUiAction::SetNumber("rust-analyzer.maxJobs".into(), 2.5));
        assert!(view.validation_errors.contains_key("rust-analyzer.maxJobs"));
        view.handle_action(SettingsUiAction::SetNumber("rust-analyzer.maxJobs".into(), 8.0));
        assert!(!view.validation_errors.contains_key("rust-analyzer.maxJobs"));

        // 6. @modified filter catches modified settings
        view.handle_action(SettingsUiAction::Search("@modified".into()));
        assert!(view
            .state
            .get_filtered()
            .iter()
            .any(|i| i.key == "rust-analyzer.maxJobs"));

        // 7. Workspace scope tab & [language] override (`@lang:rust`) persist via comment-preserving JSONC
        view.handle_action(SettingsUiAction::SetScope(SettingsScope::Workspace));
        view.handle_action(SettingsUiAction::Search("@lang:rust".into()));
        assert_eq!(view.active_language_override.as_deref(), Some("rust"));
        view.handle_action(SettingsUiAction::SetNumber("editor.tabSize".into(), 2.0));
        let ws_raw = std::fs::read_to_string(&ws_path).unwrap();
        assert!(ws_raw.contains("// Workspace comment"));
        assert!(ws_raw.contains("\"[rust]\""));
        assert!(ws_raw.contains("\"editor.tabSize\": 2"));

        // 8. Restricted Mode locks restricted settings in Workspace scope & renders lock notice
        cfg.set_workspace_trusted(false);
        view.sync_from_config(&cfg);
        assert!(view.is_restricted_mode);
        view.handle_action(SettingsUiAction::Search(String::new()));
        view.handle_action(SettingsUiAction::SetString(
            "rust-analyzer.server.path".into(),
            "/evil/bin".into(),
        ));
        assert!(view
            .validation_errors
            .contains_key("rust-analyzer.server.path"));

        // 9. Render toolbar with Scope Tabs & "Open Settings (JSON)" button and click Open JSON
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Open Settings (JSON)"));
        assert!(scene.contains_text("Workspace"));
        let json_btn = view
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::OpenSettingsJson(r) => Some(*r),
                _ => None,
            })
            .expect("Open Settings (JSON) button hit target");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(json_btn.min_x() + 6.0, json_btn.min_y() + 6.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.take_open_json_request(), Some(SettingsScope::Workspace));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_workspace_language_override_multi_key_update_and_reset_preserves_siblings() {
        let cfg = ConfigurationService::new();
        cfg.load_workspace_settings(
            r#"{
                "[rust]": {
                    "editor.tabSize": 2,
                    "editor.wordWrap": "on"
                }
            }"#,
        )
        .unwrap();

        // Adding/updating a third key in Workspace `[rust]` MUST preserve existing keys.
        update_language_override_in_config(
            &cfg,
            ConfigurationTarget::Workspace,
            "rust",
            "editor.insertSpaces",
            Some(Value::Bool(false)),
        )
        .unwrap();
        let block = cfg
            .inspect("[rust]", None)
            .workspace_value
            .expect("workspace [rust] block must exist");
        let obj = block.as_object().expect("[rust] must be JSON object");
        assert_eq!(obj.get("editor.tabSize"), Some(&serde_json::json!(2)));
        assert_eq!(obj.get("editor.wordWrap"), Some(&serde_json::json!("on")));
        assert_eq!(obj.get("editor.insertSpaces"), Some(&serde_json::json!(false)));

        // Resetting one key in Workspace `[rust]` MUST NOT wipe sibling keys.
        update_language_override_in_config(
            &cfg,
            ConfigurationTarget::Workspace,
            "rust",
            "editor.tabSize",
            None,
        )
        .unwrap();
        let block_after_reset = cfg
            .inspect("[rust]", None)
            .workspace_value
            .expect("workspace [rust] block must still exist after removing one key");
        let obj2 = block_after_reset.as_object().unwrap();
        assert!(!obj2.contains_key("editor.tabSize"));
        assert_eq!(obj2.get("editor.wordWrap"), Some(&serde_json::json!("on")));
        assert_eq!(obj2.get("editor.insertSpaces"), Some(&serde_json::json!(false)));

        // Removing the remaining keys cleans up the empty `[rust]` block.
        update_language_override_in_config(
            &cfg,
            ConfigurationTarget::Workspace,
            "rust",
            "editor.wordWrap",
            None,
        )
        .unwrap();
        update_language_override_in_config(
            &cfg,
            ConfigurationTarget::Workspace,
            "rust",
            "editor.insertSpaces",
            None,
        )
        .unwrap();
        assert!(cfg.inspect("[rust]", None).workspace_value.is_none());
    }

    #[test]
    fn test_folder_scope_empty_guard_and_multi_root_folder_tabs() {
        let mut view = SettingsUiView::new(SettingsUiState::new());
        view.state.open();

        // Empty-path Folder scope must NEVER resolve to a relative CWD `.vscode/settings.json`.
        view.set_scope(SettingsScope::Folder(PathBuf::new()));
        assert_eq!(view.active_scope_settings_path(), None);

        // With no workspace_folders configured, render must NOT emit a Folder scope tab.
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene_empty = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_empty);
        assert!(
            !view.hit_targets.read().iter().any(|t| matches!(
                t,
                SettingsHitTarget::ScopeTab {
                    scope: SettingsScope::Folder(_),
                    ..
                }
            )),
            "empty workspace_folders must not emit Folder scope tab"
        );

        // With multi-root workspace_folders configured, all non-empty folders get scope tabs.
        let folder_a = PathBuf::from("/ws/crate-a");
        let folder_b = PathBuf::from("/ws/crate-b");
        view.set_workspace_folders(vec![
            ("crate-a".to_string(), folder_a.clone()),
            ("crate-b".to_string(), folder_b.clone()),
        ]);
        let mut scene_multi = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_multi);
        let folder_scopes: Vec<PathBuf> = view
            .hit_targets
            .read()
            .iter()
            .filter_map(|t| match t {
                SettingsHitTarget::ScopeTab {
                    scope: SettingsScope::Folder(p),
                    ..
                } => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert!(folder_scopes.contains(&folder_a));
        assert!(folder_scopes.contains(&folder_b));

        view.set_scope(SettingsScope::Folder(folder_b.clone()));
        assert_eq!(
            view.active_scope_settings_path(),
            Some(folder_b.join(".vscode").join("settings.json"))
        );
    }
}
