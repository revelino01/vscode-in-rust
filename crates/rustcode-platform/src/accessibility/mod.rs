//! Pure-Rust semantic accessibility tree primitives, full ARIA role/state/action metadata,
//! AccessKit bridge, Audio Cues / Accessibility Signals, Accessible View (`Alt+F2`), and
//! Screen Reader mode detection (`auto` | `on` | `off`).

pub mod accessible_view;
pub mod accesskit_bridge;
pub mod signals;

pub use accessible_view::{
    AccessibleViewContent, AccessibleViewKind, AccessibleViewProvider, AccessibleViewState,
};
pub use accesskit_bridge::{
    map_role_to_accesskit, AccessKitBridge, AccessibilityAction, ExtendedAccessibilityAction,
    NodeIdRegistry,
};
pub use signals::{
    synthesize_pcm_mono_f32, AccessibilitySignal, AccessibilitySignalService,
    AccessibilitySignalsConfig, RecordingSignalSink, SignalConfig, SignalEvent, SignalSink,
    SignalTriggerMode, ToneDescriptor, ToneNote, Waveform,
};

use crate::render::geometry::{Point, Rect};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Screen-reader live region politeness level (`aria-live`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccessibleLive {
    Off,
    Polite,
    Assertive,
}

/// Checked / pressed tri-state (`aria-checked` / `aria-pressed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessibleCheckedState {
    Unchecked,
    Checked,
    Mixed,
}

/// Validation state (`aria-invalid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessibleInvalidState {
    True,
    Grammar,
    Spelling,
}

/// Widget layout orientation (`aria-orientation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessibleOrientation {
    Horizontal,
    Vertical,
}

/// Popup type triggered by a widget (`aria-haspopup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessibleHasPopup {
    Menu,
    Listbox,
    Tree,
    Grid,
    Dialog,
}

/// Current-item indicator within a container (`aria-current`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessibleCurrent {
    False,
    True,
    Page,
    Step,
    Location,
    Date,
    Time,
}

/// Text selection range within a node's `value`, expressed as UTF-8 byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AccessibleTextSelection {
    pub anchor: usize,
    pub focus: usize,
}

/// Optional explicit line rectangle and per-grapheme widths (in logical pixels) for a single
/// line of a `TextEditor` / `TextInput` node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessibleLineLayout {
    pub bounds: Rect,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub char_positions: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub char_widths: Vec<f32>,
}

/// Layout metrics attached to `TextEditor` / `TextInput` nodes so [`AccessKitBridge`] produces
/// exact per-line and per-character `Role::TextRun` bounding boxes for magnifiers & screen readers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessibleTextMetrics {
    pub line_height: f32,
    pub char_width: f32,
    #[serde(default)]
    pub padding_left: f32,
    #[serde(default)]
    pub padding_top: f32,
    #[serde(default)]
    pub scroll_offset_x: f32,
    #[serde(default)]
    pub scroll_offset_y: f32,
    /// Optional explicit per-line geometry (overrides uniform `line_height` / `char_width` when provided).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<AccessibleLineLayout>,
}

impl AccessibleTextMetrics {
    pub fn monospace(line_height: f32, char_width: f32) -> Self {
        Self {
            line_height: line_height.max(1.0),
            char_width: char_width.max(1.0),
            padding_left: 0.0,
            padding_top: 0.0,
            scroll_offset_x: 0.0,
            scroll_offset_y: 0.0,
            lines: Vec::new(),
        }
    }

    pub fn with_padding(mut self, left: f32, top: f32) -> Self {
        self.padding_left = left;
        self.padding_top = top;
        self
    }

    pub fn with_scroll_offset(mut self, x: f32, y: f32) -> Self {
        self.scroll_offset_x = x;
        self.scroll_offset_y = y;
        self
    }

    pub fn with_lines(mut self, lines: Vec<AccessibleLineLayout>) -> Self {
        self.lines = lines;
        self
    }
}

/// Configures `editor.accessibilitySupport` behavior (`auto` | `on` | `off`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessibilitySupport {
    #[default]
    Auto,
    On,
    Off,
}

impl AccessibilitySupport {
    pub fn from_config_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "on" => Self::On,
            "off" => Self::Off,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Resolve whether Screen Reader optimizations should be enabled given OS detection
    /// (`detect_os_screen_reader()`) and live AccessKit consumer attachment.
    pub fn is_screen_reader_active(self, os_detected: bool, accesskit_active: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Auto => os_detected || accesskit_active,
        }
    }
}

/// Environment variable override for deterministic Screen Reader detection in tests/CI
/// (`RUSTCODE_SCREEN_READER=1|true|on` or `0|false|off`).
pub const ENV_SCREEN_READER_OVERRIDE: &str = "RUSTCODE_SCREEN_READER";

/// Probe the host OS for an active screen reader (honoring `RUSTCODE_SCREEN_READER` first):
/// - **Windows**: `SystemParametersInfoW(SPI_GETSCREENREADER)`.
/// - **macOS**: `defaults read com.apple.universalaccess voiceOverOnOffKey`.
/// - **Linux**: `ACCESSIBILITY_ENABLED`, `QT_ACCESSIBILITY`, `ORCA_RUNNING`, `GTK_MODULES`.
pub fn detect_os_screen_reader() -> bool {
    if let Ok(raw) = std::env::var(ENV_SCREEN_READER_OVERRIDE) {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => return true,
            "0" | "false" | "off" | "no" => return false,
            _ => {}
        }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETSCREENREADER,
        };
        let mut running: i32 = 0;
        // SAFETY: `SystemParametersInfoW(SPI_GETSCREENREADER, ...)` writes a `BOOL` (`i32`)
        // to `running` when given its valid mutable pointer.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETSCREENREADER,
                0,
                (&mut running as *mut i32).cast(),
                0,
            )
        };
        ok != 0 && running != 0
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/defaults")
            .args(["read", "com.apple.universalaccess", "voiceOverOnOffKey"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
    }

    #[cfg(target_os = "linux")]
    {
        let truthy = |var: &str| {
            std::env::var(var)
                .ok()
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        };
        if truthy("ACCESSIBILITY_ENABLED")
            || truthy("QT_ACCESSIBILITY")
            || truthy("ORCA_RUNNING")
        {
            return true;
        }
        std::env::var("GTK_MODULES").ok().is_some_and(|mods| {
            let lower = mods.to_ascii_lowercase();
            lower.contains("gail") || lower.contains("atk-bridge")
        })
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// Stateful controller tracking `editor.accessibilitySupport` (`auto`/`on`/`off`),
/// OS screen-reader probe status, and live AccessKit adapter activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenReaderModeController {
    support: AccessibilitySupport,
    os_detected: bool,
    accesskit_active: bool,
}

impl Default for ScreenReaderModeController {
    fn default() -> Self {
        Self::new(AccessibilitySupport::Auto)
    }
}

impl ScreenReaderModeController {
    pub fn new(support: AccessibilitySupport) -> Self {
        Self {
            support,
            os_detected: false,
            accesskit_active: false,
        }
    }

    pub fn with_os_probe(mut self) -> Self {
        self.os_detected = detect_os_screen_reader();
        self
    }

    pub fn set_support(&mut self, support: AccessibilitySupport) -> bool {
        let prev = self.is_active();
        self.support = support;
        self.is_active() != prev
    }

    pub fn set_os_detected(&mut self, detected: bool) -> bool {
        let prev = self.is_active();
        self.os_detected = detected;
        self.is_active() != prev
    }

    pub fn set_accesskit_active(&mut self, active: bool) -> bool {
        let prev = self.is_active();
        self.accesskit_active = active;
        self.is_active() != prev
    }

    pub fn refresh_os_detection(&mut self) -> bool {
        let detected = detect_os_screen_reader();
        self.set_os_detected(detected)
    }

    pub fn support(&self) -> AccessibilitySupport {
        self.support
    }

    pub fn os_detected(&self) -> bool {
        self.os_detected
    }

    pub fn accesskit_active(&self) -> bool {
        self.accesskit_active
    }

    pub fn is_active(&self) -> bool {
        self.support
            .is_screen_reader_active(self.os_detected, self.accesskit_active)
    }
}

/// Complete WAI-ARIA + workbench semantic role set mapped to `accesskit::Role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccessibleRole {
    Window,
    Toolbar,
    Sidebar,
    Tree,
    TreeItem,
    TabList,
    Tab,
    Breadcrumb,
    BreadcrumbItem,
    TextEditor,
    ScrollBar,
    Panel,
    StatusBar,
    Button,
    Dialog,
    TextInput,
    List,
    ListItem,
    StaticText,
    // Extended WAI-ARIA / IDE roles (M8.3)
    Alert,
    AlertDialog,
    Application,
    CheckBox,
    Code,
    ColumnHeader,
    ComboBox,
    Comment,
    Document,
    EditableComboBox,
    Grid,
    GridCell,
    Group,
    Heading,
    Image,
    Link,
    ListBox,
    ListBoxOption,
    Log,
    Main,
    Menu,
    MenuBar,
    MenuItem,
    MenuItemCheckBox,
    MenuItemRadio,
    Navigation,
    Note,
    PasswordInput,
    ProgressBar,
    RadioButton,
    RadioGroup,
    Region,
    Row,
    RowHeader,
    Search,
    SearchInput,
    Slider,
    SpinButton,
    Splitter,
    Suggestion,
    Switch,
    Table,
    TabPanel,
    Terminal,
    Tooltip,
    TreeGrid,
    WebView,
}

impl AccessibleRole {
    /// Every defined [`AccessibleRole`] variant (useful for exhaustive mapping checks).
    pub const ALL: &'static [AccessibleRole] = &[
        Self::Window,
        Self::Toolbar,
        Self::Sidebar,
        Self::Tree,
        Self::TreeItem,
        Self::TabList,
        Self::Tab,
        Self::Breadcrumb,
        Self::BreadcrumbItem,
        Self::TextEditor,
        Self::ScrollBar,
        Self::Panel,
        Self::StatusBar,
        Self::Button,
        Self::Dialog,
        Self::TextInput,
        Self::List,
        Self::ListItem,
        Self::StaticText,
        Self::Alert,
        Self::AlertDialog,
        Self::Application,
        Self::CheckBox,
        Self::Code,
        Self::ColumnHeader,
        Self::ComboBox,
        Self::Comment,
        Self::Document,
        Self::EditableComboBox,
        Self::Grid,
        Self::GridCell,
        Self::Group,
        Self::Heading,
        Self::Image,
        Self::Link,
        Self::ListBox,
        Self::ListBoxOption,
        Self::Log,
        Self::Main,
        Self::Menu,
        Self::MenuBar,
        Self::MenuItem,
        Self::MenuItemCheckBox,
        Self::MenuItemRadio,
        Self::Navigation,
        Self::Note,
        Self::PasswordInput,
        Self::ProgressBar,
        Self::RadioButton,
        Self::RadioGroup,
        Self::Region,
        Self::Row,
        Self::RowHeader,
        Self::Search,
        Self::SearchInput,
        Self::Slider,
        Self::SpinButton,
        Self::Splitter,
        Self::Suggestion,
        Self::Switch,
        Self::Table,
        Self::TabPanel,
        Self::Terminal,
        Self::Tooltip,
        Self::TreeGrid,
        Self::WebView,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Window => "Window",
            Self::Toolbar => "Toolbar",
            Self::Sidebar => "Sidebar",
            Self::Tree => "Tree",
            Self::TreeItem => "TreeItem",
            Self::TabList => "TabList",
            Self::Tab => "Tab",
            Self::Breadcrumb => "Breadcrumb",
            Self::BreadcrumbItem => "BreadcrumbItem",
            Self::TextEditor => "TextEditor",
            Self::ScrollBar => "ScrollBar",
            Self::Panel => "Panel",
            Self::StatusBar => "StatusBar",
            Self::Button => "Button",
            Self::Dialog => "Dialog",
            Self::TextInput => "TextInput",
            Self::List => "List",
            Self::ListItem => "ListItem",
            Self::StaticText => "StaticText",
            Self::Alert => "Alert",
            Self::AlertDialog => "AlertDialog",
            Self::Application => "Application",
            Self::CheckBox => "CheckBox",
            Self::Code => "Code",
            Self::ColumnHeader => "ColumnHeader",
            Self::ComboBox => "ComboBox",
            Self::Comment => "Comment",
            Self::Document => "Document",
            Self::EditableComboBox => "EditableComboBox",
            Self::Grid => "Grid",
            Self::GridCell => "GridCell",
            Self::Group => "Group",
            Self::Heading => "Heading",
            Self::Image => "Image",
            Self::Link => "Link",
            Self::ListBox => "ListBox",
            Self::ListBoxOption => "ListBoxOption",
            Self::Log => "Log",
            Self::Main => "Main",
            Self::Menu => "Menu",
            Self::MenuBar => "MenuBar",
            Self::MenuItem => "MenuItem",
            Self::MenuItemCheckBox => "MenuItemCheckBox",
            Self::MenuItemRadio => "MenuItemRadio",
            Self::Navigation => "Navigation",
            Self::Note => "Note",
            Self::PasswordInput => "PasswordInput",
            Self::ProgressBar => "ProgressBar",
            Self::RadioButton => "RadioButton",
            Self::RadioGroup => "RadioGroup",
            Self::Region => "Region",
            Self::Row => "Row",
            Self::RowHeader => "RowHeader",
            Self::Search => "Search",
            Self::SearchInput => "SearchInput",
            Self::Slider => "Slider",
            Self::SpinButton => "SpinButton",
            Self::Splitter => "Splitter",
            Self::Suggestion => "Suggestion",
            Self::Switch => "Switch",
            Self::Table => "Table",
            Self::TabPanel => "TabPanel",
            Self::Terminal => "Terminal",
            Self::Tooltip => "Tooltip",
            Self::TreeGrid => "TreeGrid",
            Self::WebView => "WebView",
        }
    }

    /// Parse a standard WAI-ARIA role token (case-insensitive, e.g. `"checkbox"`, `"progressbar"`).
    pub fn from_aria_role(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "window" => Some(Self::Window),
            "toolbar" => Some(Self::Toolbar),
            "complementary" | "sidebar" => Some(Self::Sidebar),
            "tree" => Some(Self::Tree),
            "treeitem" => Some(Self::TreeItem),
            "tablist" => Some(Self::TabList),
            "tab" => Some(Self::Tab),
            "tabpanel" => Some(Self::TabPanel),
            "navigation" => Some(Self::Navigation),
            "breadcrumb" => Some(Self::Breadcrumb),
            "textbox" | "textinput" => Some(Self::TextInput),
            "multilinetextinput" | "texteditor" => Some(Self::TextEditor),
            "scrollbar" => Some(Self::ScrollBar),
            "panel" | "pane" => Some(Self::Panel),
            "status" | "statusbar" => Some(Self::StatusBar),
            "button" => Some(Self::Button),
            "dialog" => Some(Self::Dialog),
            "alertdialog" => Some(Self::AlertDialog),
            "alert" => Some(Self::Alert),
            "application" => Some(Self::Application),
            "checkbox" => Some(Self::CheckBox),
            "radio" | "radiobutton" => Some(Self::RadioButton),
            "radiogroup" => Some(Self::RadioGroup),
            "switch" => Some(Self::Switch),
            "combobox" => Some(Self::ComboBox),
            "editablecombobox" => Some(Self::EditableComboBox),
            "list" => Some(Self::List),
            "listitem" => Some(Self::ListItem),
            "listbox" => Some(Self::ListBox),
            "option" | "listboxoption" => Some(Self::ListBoxOption),
            "menu" => Some(Self::Menu),
            "menubar" => Some(Self::MenuBar),
            "menuitem" => Some(Self::MenuItem),
            "menuitemcheckbox" => Some(Self::MenuItemCheckBox),
            "menuitemradio" => Some(Self::MenuItemRadio),
            "grid" => Some(Self::Grid),
            "treegrid" => Some(Self::TreeGrid),
            "gridcell" | "cell" => Some(Self::GridCell),
            "table" => Some(Self::Table),
            "row" => Some(Self::Row),
            "columnheader" => Some(Self::ColumnHeader),
            "rowheader" => Some(Self::RowHeader),
            "group" => Some(Self::Group),
            "heading" => Some(Self::Heading),
            "img" | "image" => Some(Self::Image),
            "link" => Some(Self::Link),
            "log" => Some(Self::Log),
            "main" => Some(Self::Main),
            "note" => Some(Self::Note),
            "password" | "passwordinput" => Some(Self::PasswordInput),
            "progressbar" => Some(Self::ProgressBar),
            "region" => Some(Self::Region),
            "search" => Some(Self::Search),
            "searchbox" | "searchinput" => Some(Self::SearchInput),
            "slider" => Some(Self::Slider),
            "spinbutton" => Some(Self::SpinButton),
            "separator" | "splitter" => Some(Self::Splitter),
            "code" => Some(Self::Code),
            "comment" => Some(Self::Comment),
            "suggestion" => Some(Self::Suggestion),
            "document" => Some(Self::Document),
            "terminal" => Some(Self::Terminal),
            "tooltip" => Some(Self::Tooltip),
            "webview" => Some(Self::WebView),
            "label" | "statictext" => Some(Self::StaticText),
            _ => None,
        }
    }

    /// Returns `true` for roles that emit `Role::TextRun` children when `value` is present.
    pub fn supports_text_runs(self) -> bool {
        matches!(
            self,
            Self::TextEditor
                | Self::TextInput
                | Self::SearchInput
                | Self::PasswordInput
                | Self::EditableComboBox
                | Self::Terminal
        )
    }
}

impl fmt::Display for AccessibleRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AccessibleState {
    pub focused: bool,
    pub selected: bool,
    pub expanded: Option<bool>,
    pub disabled: bool,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<AccessibleCheckedState>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalid: Option<AccessibleInvalidState>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub multiselectable: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub live_atomic: bool,
}

impl AccessibleState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    pub fn with_selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn with_expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn with_checked(mut self, checked: AccessibleCheckedState) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn with_required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    pub fn with_busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn with_invalid(mut self, invalid: AccessibleInvalidState) -> Self {
        self.invalid = Some(invalid);
        self
    }

    pub fn with_multiselectable(mut self, multiselectable: bool) -> Self {
        self.multiselectable = multiselectable;
        self
    }

    pub fn with_hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    pub fn with_modal(mut self, modal: bool) -> Self {
        self.modal = Some(modal);
        self
    }

    pub fn with_live_atomic(mut self, atomic: bool) -> Self {
        self.live_atomic = atomic;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessibleNode {
    pub id: String,
    pub role: AccessibleRole,
    pub name: String,
    pub value: Option<String>,
    pub description: Option<String>,
    pub bounds: Rect,
    pub state: AccessibleState,
    pub actions: Vec<String>,
    pub children: Vec<AccessibleNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<AccessibleLive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_selection: Option<AccessibleTextSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos_in_set: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_size: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orientation: Option<AccessibleOrientation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_popup: Option<AccessibleHasPopup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aria_current: Option<AccessibleCurrent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numeric_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_metrics: Option<AccessibleTextMetrics>,
}

impl AccessibleNode {
    pub fn new(
        id: impl Into<String>,
        role: AccessibleRole,
        name: impl Into<String>,
        bounds: Rect,
    ) -> Self {
        Self {
            id: id.into(),
            role,
            name: name.into(),
            value: None,
            description: None,
            bounds,
            state: AccessibleState::default(),
            actions: Vec::new(),
            children: Vec::new(),
            live: None,
            text_selection: None,
            level: None,
            pos_in_set: None,
            set_size: None,
            orientation: None,
            has_popup: None,
            aria_current: None,
            placeholder: None,
            keyboard_shortcut: None,
            tooltip: None,
            numeric_value: None,
            min_value: None,
            max_value: None,
            row_count: None,
            column_count: None,
            row_index: None,
            column_index: None,
            text_metrics: None,
        }
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_state(mut self, state: AccessibleState) -> Self {
        self.state = state;
        self
    }

    pub fn with_focused(mut self, focused: bool) -> Self {
        self.state.focused = focused;
        self
    }

    pub fn with_selected(mut self, selected: bool) -> Self {
        self.state.selected = selected;
        self
    }

    pub fn with_expanded(mut self, expanded: bool) -> Self {
        self.state.expanded = Some(expanded);
        self
    }

    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.state.disabled = disabled;
        self
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.state.read_only = read_only;
        self
    }

    pub fn with_checked(mut self, checked: AccessibleCheckedState) -> Self {
        self.state.checked = Some(checked);
        self
    }

    pub fn with_required(mut self, required: bool) -> Self {
        self.state.required = required;
        self
    }

    pub fn with_busy(mut self, busy: bool) -> Self {
        self.state.busy = busy;
        self
    }

    pub fn with_invalid(mut self, invalid: AccessibleInvalidState) -> Self {
        self.state.invalid = Some(invalid);
        self
    }

    pub fn with_live(mut self, live: AccessibleLive) -> Self {
        self.live = Some(live);
        self
    }

    pub fn with_live_atomic(mut self, atomic: bool) -> Self {
        self.state.live_atomic = atomic;
        self
    }

    pub fn with_text_selection(mut self, anchor: usize, focus: usize) -> Self {
        self.text_selection = Some(AccessibleTextSelection { anchor, focus });
        self
    }

    pub fn with_text_metrics(mut self, metrics: AccessibleTextMetrics) -> Self {
        self.text_metrics = Some(metrics);
        self
    }

    pub fn with_level(mut self, level: usize) -> Self {
        self.level = Some(level);
        self
    }

    pub fn with_pos_in_set(mut self, pos: usize) -> Self {
        self.pos_in_set = Some(pos);
        self
    }

    pub fn with_set_size(mut self, size: usize) -> Self {
        self.set_size = Some(size);
        self
    }

    pub fn with_orientation(mut self, orientation: AccessibleOrientation) -> Self {
        self.orientation = Some(orientation);
        self
    }

    pub fn with_has_popup(mut self, popup: AccessibleHasPopup) -> Self {
        self.has_popup = Some(popup);
        self
    }

    pub fn with_aria_current(mut self, current: AccessibleCurrent) -> Self {
        self.aria_current = Some(current);
        self
    }

    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn with_keyboard_shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.keyboard_shortcut = Some(shortcut.into());
        self
    }

    pub fn with_tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn with_numeric_range(mut self, value: f64, min: Option<f64>, max: Option<f64>) -> Self {
        self.numeric_value = Some(value);
        self.min_value = min;
        self.max_value = max;
        self
    }

    pub fn with_grid_dimensions(mut self, rows: usize, cols: usize) -> Self {
        self.row_count = Some(rows);
        self.column_count = Some(cols);
        self
    }

    pub fn with_grid_position(mut self, row: usize, col: usize) -> Self {
        self.row_index = Some(row);
        self.column_index = Some(col);
        self
    }

    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.actions.push(action.into());
        self
    }

    pub fn with_actions<I, S>(mut self, actions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.actions.extend(actions.into_iter().map(Into::into));
        self
    }

    pub fn add_child(&mut self, child: AccessibleNode) {
        self.children.push(child);
    }

    pub fn with_child(mut self, child: AccessibleNode) -> Self {
        self.children.push(child);
        self
    }

    pub fn with_children(mut self, children: Vec<AccessibleNode>) -> Self {
        self.children.extend(children);
        self
    }

    pub fn count_nodes(&self) -> usize {
        1 + self
            .children
            .iter()
            .map(Self::count_nodes)
            .sum::<usize>()
    }

    pub fn find_by_id(&self, id: &str) -> Option<&AccessibleNode> {
        if self.id == id {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find_by_id(id) {
                return Some(found);
            }
        }
        None
    }

    pub fn collect_by_role<'a>(
        &'a self,
        role: AccessibleRole,
        out: &mut Vec<&'a AccessibleNode>,
    ) {
        if self.role == role {
            out.push(self);
        }
        for child in &self.children {
            child.collect_by_role(role, out);
        }
    }

    pub fn find_focused(&self) -> Option<&AccessibleNode> {
        for child in &self.children {
            if let Some(focused) = child.find_focused() {
                return Some(focused);
            }
        }
        if self.state.focused {
            Some(self)
        } else {
            None
        }
    }

    pub fn hit_test(&self, point: Point) -> Option<&AccessibleNode> {
        if self.state.hidden
            || self.bounds.width() <= 0.0
            || self.bounds.height() <= 0.0
            || !self.bounds.contains(point)
        {
            return None;
        }
        for child in self.children.iter().rev() {
            if let Some(hit) = child.hit_test(point) {
                return Some(hit);
            }
        }
        Some(self)
    }

    pub fn collect_flat<'a>(&'a self, out: &mut Vec<&'a AccessibleNode>) {
        out.push(self);
        for child in &self.children {
            child.collect_flat(out);
        }
    }
}

/// Convenience builder for a single-line or multi-line text input [`AccessibleNode`] complete
/// with UTF-8 clamped selection anchor/focus, placeholder, and cell geometry metrics so
/// [`AccessKitBridge`] emits accurate `Role::TextRun` children.
#[allow(clippy::too_many_arguments)]
pub fn build_text_input_node(
    id: impl Into<String>,
    role: AccessibleRole,
    label: impl Into<String>,
    bounds: Rect,
    text: impl Into<String>,
    anchor_byte: usize,
    focus_byte: usize,
    metrics: AccessibleTextMetrics,
) -> AccessibleNode {
    let text = text.into();
    let len = text.len();
    let clamp_char_boundary = |mut idx: usize| {
        idx = idx.min(len);
        while idx > 0 && !text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    };
    let anchor = clamp_char_boundary(anchor_byte);
    let focus = clamp_char_boundary(focus_byte);
    AccessibleNode::new(id, role, label, bounds)
        .with_value(text)
        .with_text_selection(anchor, focus)
        .with_text_metrics(metrics)
        .with_actions(["focus", "edit", "setTextSelection", "replaceSelectedText"])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessibilityTree {
    pub root: AccessibleNode,
}

impl AccessibilityTree {
    pub fn new(root: AccessibleNode) -> Self {
        Self { root }
    }

    pub fn node_count(&self) -> usize {
        self.root.count_nodes()
    }

    pub fn find_by_id(&self, id: &str) -> Option<&AccessibleNode> {
        self.root.find_by_id(id)
    }

    pub fn find_by_role(&self, role: AccessibleRole) -> Vec<&AccessibleNode> {
        let mut out = Vec::new();
        self.root.collect_by_role(role, &mut out);
        out
    }

    pub fn focused_node(&self) -> Option<&AccessibleNode> {
        self.root.find_focused()
    }

    pub fn hit_test(&self, point: Point) -> Option<&AccessibleNode> {
        self.root.hit_test(point)
    }

    pub fn to_flat_list(&self) -> Vec<&AccessibleNode> {
        let mut out = Vec::new();
        self.root.collect_flat(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> AccessibilityTree {
        let editor = AccessibleNode::new(
            "editor.main",
            AccessibleRole::TextEditor,
            "main.rs",
            Rect::from_xywh(100.0, 50.0, 600.0, 400.0),
        )
        .with_focused(true)
        .with_value("fn main() {}")
        .with_description("Ln 1, Col 1")
        .with_actions(["focus", "edit", "scroll"])
        .with_child(
            AccessibleNode::new(
                "editor.minimap",
                AccessibleRole::ScrollBar,
                "Minimap",
                Rect::from_xywh(616.0, 50.0, 84.0, 400.0),
            )
            .with_action("scroll"),
        );

        let editor_area = AccessibleNode::new(
            "workbench.editorArea",
            AccessibleRole::Panel,
            "Editor Area",
            Rect::from_xywh(100.0, 0.0, 600.0, 500.0),
        )
        .with_focused(true)
        .with_child(
            AccessibleNode::new(
                "workbench.tabs",
                AccessibleRole::TabList,
                "Open Editors",
                Rect::from_xywh(100.0, 0.0, 600.0, 35.0),
            )
            .with_child(
                AccessibleNode::new(
                    "tab.0",
                    AccessibleRole::Tab,
                    "main.rs",
                    Rect::from_xywh(100.0, 0.0, 120.0, 35.0),
                )
                .with_selected(true),
            ),
        )
        .with_child(editor);

        let overlay = AccessibleNode::new(
            "workbench.commandPalette",
            AccessibleRole::Dialog,
            "Command Palette",
            Rect::from_xywh(200.0, 40.0, 300.0, 200.0),
        )
        .with_child(
            AccessibleNode::new(
                "commandPalette.input",
                AccessibleRole::TextInput,
                "Type a command",
                Rect::from_xywh(210.0, 50.0, 280.0, 28.0),
            )
            .with_action("input"),
        );

        let root = AccessibleNode::new(
            "workbench.window",
            AccessibleRole::Window,
            "RustCode Workbench",
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
        )
        .with_child(editor_area)
        .with_child(overlay);

        AccessibilityTree::new(root)
    }

    #[test]
    fn test_node_count_and_flat_list() {
        let tree = sample_tree();
        assert_eq!(tree.node_count(), 8);
        let flat = tree.to_flat_list();
        assert_eq!(flat.len(), 8);
        assert_eq!(flat[0].id, "workbench.window");
        assert_eq!(flat.last().unwrap().id, "commandPalette.input");
    }

    #[test]
    fn test_find_by_id_and_role() {
        let tree = sample_tree();
        let minimap = tree.find_by_id("editor.minimap").unwrap();
        assert_eq!(minimap.role, AccessibleRole::ScrollBar);
        assert_eq!(minimap.name, "Minimap");
        assert!(tree.find_by_id("missing.node").is_none());

        let tabs = tree.find_by_role(AccessibleRole::Tab);
        assert_eq!(tabs.len(), 1);
        assert!(tabs[0].state.selected);
    }

    #[test]
    fn test_focused_node_prefers_deepest_child_and_handles_none() {
        let tree = sample_tree();
        let focused = tree.focused_node().unwrap();
        assert_eq!(focused.id, "editor.main");

        let unfocused = AccessibilityTree::new(AccessibleNode::new(
            "root",
            AccessibleRole::Window,
            "Window",
            Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
        ));
        assert!(unfocused.focused_node().is_none());
    }

    #[test]
    fn test_hit_test_reverse_paint_order_and_miss() {
        let tree = sample_tree();
        let hit_overlay = tree.hit_test(Point::new(250.0, 60.0)).unwrap();
        assert_eq!(hit_overlay.id, "commandPalette.input");

        let hit_minimap = tree.hit_test(Point::new(650.0, 100.0)).unwrap();
        assert_eq!(hit_minimap.id, "editor.minimap");

        assert!(tree.hit_test(Point::new(900.0, 100.0)).is_none());
    }

    #[test]
    fn test_serde_roundtrip() {
        let tree = sample_tree();
        let json = serde_json::to_string(&tree).unwrap();
        let decoded: AccessibilityTree = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, tree);
        assert_eq!(AccessibleRole::TextEditor.to_string(), "TextEditor");
        assert_eq!(
            AccessibleRole::from_aria_role("progressbar"),
            Some(AccessibleRole::ProgressBar)
        );
        assert_eq!(
            AccessibleRole::from_aria_role("checkbox"),
            Some(AccessibleRole::CheckBox)
        );
    }

    #[test]
    fn test_screen_reader_mode_controller_and_text_input_builder() {
        let mut ctrl = ScreenReaderModeController::new(AccessibilitySupport::Auto);
        assert!(!ctrl.is_active());
        assert!(ctrl.set_os_detected(true));
        assert!(ctrl.is_active());
        assert!(ctrl.set_support(AccessibilitySupport::Off));
        assert!(!ctrl.is_active());
        assert!(ctrl.set_support(AccessibilitySupport::On));
        assert!(ctrl.is_active());
        ctrl.set_os_detected(false);
        assert!(ctrl.is_active());
        ctrl.set_support(AccessibilitySupport::Auto);
        assert!(!ctrl.is_active());
        assert!(ctrl.set_accesskit_active(true));
        assert!(ctrl.is_active());

        // UTF-8 byte clamping on non-boundary index.
        let node = build_text_input_node(
            "search.input",
            AccessibleRole::SearchInput,
            "Search",
            Rect::from_xywh(0.0, 0.0, 200.0, 24.0),
            "héllo",
            2, // inside 2-byte 'é' (bytes 1..3)
            99,
            AccessibleTextMetrics::monospace(20.0, 8.0),
        );
        let sel = node.text_selection.unwrap();
        assert_eq!(sel.anchor, 1);
        assert_eq!(sel.focus, "héllo".len());
    }

    #[test]
    fn test_hit_test_ignores_zero_sized_and_hidden_nodes() {
        let visible_btn = AccessibleNode::new(
            "visible_btn",
            AccessibleRole::Button,
            "Visible Button",
            Rect::from_xywh(80.0, 80.0, 100.0, 40.0),
        );
        let zero_box = AccessibleNode::new(
            "zero_overlay",
            AccessibleRole::Panel,
            "Collapsed",
            Rect::from_xywh(100.0, 100.0, 0.0, 0.0),
        );
        let zero_w = AccessibleNode::new(
            "zero_w_overlay",
            AccessibleRole::Panel,
            "Zero Width",
            Rect::from_xywh(100.0, 90.0, 0.0, 30.0),
        );
        let zero_h = AccessibleNode::new(
            "zero_h_overlay",
            AccessibleRole::Panel,
            "Zero Height",
            Rect::from_xywh(90.0, 100.0, 40.0, 0.0),
        );
        let hidden_overlay = AccessibleNode::new(
            "hidden_overlay",
            AccessibleRole::Panel,
            "Hidden",
            Rect::from_xywh(80.0, 80.0, 100.0, 40.0),
        )
        .with_state(AccessibleState::new().with_hidden(true));

        let root = AccessibleNode::new(
            "root",
            AccessibleRole::Window,
            "Window",
            Rect::from_xywh(0.0, 0.0, 400.0, 400.0),
        )
        .with_child(visible_btn)
        .with_child(zero_box)
        .with_child(zero_w)
        .with_child(zero_h)
        .with_child(hidden_overlay);

        let tree = AccessibilityTree::new(root);
        let hit = tree.hit_test(Point::new(100.0, 100.0)).unwrap();
        assert_eq!(hit.id, "visible_btn");
    }
}
