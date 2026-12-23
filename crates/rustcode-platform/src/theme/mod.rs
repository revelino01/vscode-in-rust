//! Theme service loading VS Code theme JSON files.

pub mod scope_matcher;

pub use scope_matcher::{
    FontStyle, ResolvedSemanticStyle, ResolvedTokenStyle, SemanticTokenMatcher, SemanticTokenRule,
    SemanticTokenSelector, SemanticTokenStyle, TextMateRule, TextMateThemeMatcher,
};

use crate::configuration::{ConfigurationService, ConfigurationTarget};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// VS Code's default color theme (`workbench.colorTheme`) for dark mode.
pub const DEFAULT_DARK_COLOR_THEME: &str = "Dark 2026";
/// VS Code's default color theme for light mode (`workbench.preferredLightColorTheme`).
pub const DEFAULT_LIGHT_COLOR_THEME: &str = "Light 2026";

const EMBEDDED_DARK_VS_JSON: &str =
    include_str!("../../../../resources/default-themes/dark_vs.json");
const EMBEDDED_LIGHT_VS_JSON: &str =
    include_str!("../../../../resources/default-themes/light_vs.json");
const EMBEDDED_DARK_PLUS_JSON: &str =
    include_str!("../../../../resources/default-themes/dark_plus.json");
const EMBEDDED_LIGHT_PLUS_JSON: &str =
    include_str!("../../../../resources/default-themes/light_plus.json");
const EMBEDDED_DARK_MODERN_JSON: &str =
    include_str!("../../../../resources/default-themes/dark_modern.json");
const EMBEDDED_LIGHT_MODERN_JSON: &str =
    include_str!("../../../../resources/default-themes/light_modern.json");
const EMBEDDED_DARK_2026_JSON: &str =
    include_str!("../../../../resources/default-themes/dark_2026.json");
const EMBEDDED_LIGHT_2026_JSON: &str =
    include_str!("../../../../resources/default-themes/light_2026.json");
const EMBEDDED_MONOKAI_JSON: &str =
    include_str!("../../../../resources/default-themes/monokai.json");
const EMBEDDED_MONOKAI_DIMMED_JSON: &str =
    include_str!("../../../../resources/default-themes/monokai_dimmed.json");
const EMBEDDED_SOLARIZED_DARK_JSON: &str =
    include_str!("../../../../resources/default-themes/solarized_dark.json");
const EMBEDDED_SOLARIZED_LIGHT_JSON: &str =
    include_str!("../../../../resources/default-themes/solarized_light.json");
const EMBEDDED_ABYSS_JSON: &str =
    include_str!("../../../../resources/default-themes/abyss.json");
const EMBEDDED_KIMBIE_DARK_JSON: &str =
    include_str!("../../../../resources/default-themes/kimbie_dark.json");
const EMBEDDED_QUIETLIGHT_JSON: &str =
    include_str!("../../../../resources/default-themes/quietlight.json");
const EMBEDDED_RED_JSON: &str =
    include_str!("../../../../resources/default-themes/red.json");
const EMBEDDED_TOMORROW_NIGHT_BLUE_JSON: &str =
    include_str!("../../../../resources/default-themes/tomorrow_night_blue.json");
const EMBEDDED_SETI_ICON_THEME_JSON: &str =
    include_str!("../../../../resources/icon-themes/vs-seti-icon-theme.json");
const EMBEDDED_HC_BLACK_JSON: &str =
    include_str!("../../../../resources/themes/hc_black.json");
const EMBEDDED_HC_LIGHT_JSON: &str =
    include_str!("../../../../resources/themes/hc_light.json");

fn lookup_embedded_theme_by_include(include_path: &str) -> Option<&'static str> {
    let file_name = Path::new(include_path)
        .file_name()
        .and_then(|n| n.to_str())?
        .to_ascii_lowercase();
    match file_name.as_str() {
        "dark_vs.json" => Some(EMBEDDED_DARK_VS_JSON),
        "light_vs.json" => Some(EMBEDDED_LIGHT_VS_JSON),
        "dark_plus.json" => Some(EMBEDDED_DARK_PLUS_JSON),
        "light_plus.json" => Some(EMBEDDED_LIGHT_PLUS_JSON),
        "dark_modern.json" => Some(EMBEDDED_DARK_MODERN_JSON),
        "light_modern.json" => Some(EMBEDDED_LIGHT_MODERN_JSON),
        "dark_2026.json" => Some(EMBEDDED_DARK_2026_JSON),
        "light_2026.json" => Some(EMBEDDED_LIGHT_2026_JSON),
        "monokai.json" => Some(EMBEDDED_MONOKAI_JSON),
        "monokai_dimmed.json" => Some(EMBEDDED_MONOKAI_DIMMED_JSON),
        "solarized_dark.json" => Some(EMBEDDED_SOLARIZED_DARK_JSON),
        "solarized_light.json" => Some(EMBEDDED_SOLARIZED_LIGHT_JSON),
        "abyss.json" => Some(EMBEDDED_ABYSS_JSON),
        "kimbie_dark.json" => Some(EMBEDDED_KIMBIE_DARK_JSON),
        "quietlight.json" => Some(EMBEDDED_QUIETLIGHT_JSON),
        "red.json" => Some(EMBEDDED_RED_JSON),
        "tomorrow_night_blue.json" => Some(EMBEDDED_TOMORROW_NIGHT_BLUE_JSON),
        "hc_black.json" => Some(EMBEDDED_HC_BLACK_JSON),
        "hc_light.json" => Some(EMBEDDED_HC_LIGHT_JSON),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeKind {
    Dark,
    Light,
    HighContrast,
    HighContrastLight,
}

impl ThemeKind {
    pub fn is_high_contrast(self) -> bool {
        matches!(self, Self::HighContrast | Self::HighContrastLight)
    }

    pub fn is_light(self) -> bool {
        matches!(self, Self::Light | Self::HighContrastLight)
    }
}

/// Returns `true` when a desktop/GTK theme name indicates High Contrast mode
/// (e.g. `HighContrast`, `HighContrastInverse`, `HighContrast:dark`, `Adwaita-HighContrast`).
pub fn is_high_contrast_theme_name(name: &str) -> bool {
    let cleaned = name
        .trim()
        .trim_matches('\'')
        .trim_matches('"')
        .to_ascii_lowercase();
    let base = cleaned.split(':').next().unwrap_or(&cleaned);
    base.contains("highcontrast")
        || base.contains("high-contrast")
        || base.contains("high_contrast")
        || base.contains("high contrast")
}

/// Parse GTK 3/4 `settings.ini` contents for `gtk-theme-name=HighContrast...`.
pub fn parse_gtk_settings_ini_high_contrast(contents: &str) -> bool {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            if key.trim().eq_ignore_ascii_case("gtk-theme-name")
                && is_high_contrast_theme_name(value)
            {
                return true;
            }
        }
    }
    false
}

/// Parse `gdbus` / `dbus-send` output from `org.freedesktop.portal.Settings.Read`
/// for `org.freedesktop.appearance` / `contrast` (`uint32 1` => high contrast).
pub fn parse_freedesktop_contrast_output(stdout: &str) -> bool {
    let lower = stdout.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    // gdbus prints `(<<uint32 1>>,)` or `(<uint32 1>,)` or `(<1>,)`; dbus-send prints `variant uint32 1`.
    tokens.windows(2).any(|w| w == ["uint32", "1"])
        || tokens == ["1"]
        || lower.contains("<1>")
}

/// Detect whether the host OS currently has High Contrast mode enabled.
///
/// - **Windows**: queries `SystemParametersInfoW(SPI_GETHIGHCONTRAST)` via `windows-sys`.
/// - **macOS**: reads `com.apple.universalaccess` `increaseContrast`.
/// - **Linux**: checks `GTK_THEME` env, XDG freedesktop portal `org.freedesktop.appearance`
///   `contrast`, GNOME `gsettings` (`org.gnome.desktop.a11y.interface high-contrast` and
///   `org.gnome.desktop.interface gtk-theme`), and `~/.config/gtk-{3,4}.0/settings.ini`.
pub fn detect_os_high_contrast() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETHIGHCONTRAST,
        };
        let mut hc = HIGHCONTRASTW {
            cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
            dwFlags: 0,
            lpszDefaultScheme: std::ptr::null_mut(),
        };
        // SAFETY: `hc` is initialized with `cbSize = size_of::<HIGHCONTRASTW>()` and
        // `SystemParametersInfoW` writes only `dwFlags` and `lpszDefaultScheme` within `hc`.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                hc.cbSize,
                (&mut hc as *mut HIGHCONTRASTW).cast(),
                0,
            )
        };
        ok != 0 && (hc.dwFlags & HCF_HIGHCONTRASTON) != 0
    }
    #[cfg(target_os = "macos")]
    {
        // System Settings > Accessibility > Display > Increase contrast.
        std::process::Command::new("/usr/bin/defaults")
            .args(["read", "com.apple.universalaccess", "increaseContrast"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "1")
    }
    #[cfg(target_os = "linux")]
    {
        // 1. Fast env check: GTK_THEME=HighContrast / HighContrastInverse.
        if let Ok(gtk_theme) = std::env::var("GTK_THEME") {
            if is_high_contrast_theme_name(&gtk_theme) {
                return true;
            }
        }

        // 2. XDG Desktop Portal (works on GNOME, KDE, Sway, Hyprland, Flatpak, etc.).
        if let Ok(out) = std::process::Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                "/org/freedesktop/portal/desktop",
                "--method",
                "org.freedesktop.portal.Settings.Read",
                "org.freedesktop.appearance",
                "contrast",
            ])
            .output()
        {
            if out.status.success()
                && parse_freedesktop_contrast_output(&String::from_utf8_lossy(&out.stdout))
            {
                return true;
            }
        }

        // 3. GNOME gsettings accessibility flag & gtk-theme.
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.a11y.interface", "high-contrast"])
            .output()
        {
            if out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .eq_ignore_ascii_case("true")
            {
                return true;
            }
        }
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "gtk-theme"])
            .output()
        {
            if out.status.success()
                && is_high_contrast_theme_name(&String::from_utf8_lossy(&out.stdout))
            {
                return true;
            }
        }

        // 4. GTK 3/4 settings.ini fallback.
        if let Some(config_dir) = dirs::config_dir() {
            for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
                if let Ok(contents) = std::fs::read_to_string(config_dir.join(rel)) {
                    if parse_gtk_settings_ini_high_contrast(&contents) {
                        return true;
                    }
                }
            }
        }

        false
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenColorRule {
    pub name: Option<String>,
    pub scope: Vec<String>,
    pub foreground: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    pub font_style: Option<String>,
}

/// Semantic token styling rule from `semanticTokenColors` or `editor.semanticTokenColorCustomizations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokenColorRule {
    #[serde(default)]
    pub foreground: Option<String>,
    #[serde(default)]
    pub font_style: Option<String>,
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub italic: Option<bool>,
    #[serde(default)]
    pub underline: Option<bool>,
    #[serde(default)]
    pub strikethrough: Option<bool>,
}

impl SemanticTokenColorRule {
    pub fn from_foreground(color: impl Into<String>) -> Self {
        Self {
            foreground: Some(color.into()),
            ..Self::default()
        }
    }

    fn from_json_value(val: &serde_json::Value) -> Option<Self> {
        match val {
            serde_json::Value::String(s) => Some(Self::from_foreground(s.clone())),
            serde_json::Value::Object(obj) => Some(Self {
                foreground: obj
                    .get("foreground")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                font_style: obj
                    .get("fontStyle")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned),
                bold: obj.get("bold").and_then(|v| v.as_bool()),
                italic: obj.get("italic").and_then(|v| v.as_bool()),
                underline: obj.get("underline").and_then(|v| v.as_bool()),
                strikethrough: obj.get("strikethrough").and_then(|v| v.as_bool()),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColorTheme {
    pub name: String,
    pub kind: ThemeKind,
    pub colors: HashMap<String, String>,
    pub token_colors: Vec<TokenColorRule>,
    #[serde(default)]
    pub semantic_highlighting: Option<bool>,
    #[serde(default)]
    pub semantic_token_colors: HashMap<String, SemanticTokenColorRule>,
}

/// Case-insensitive wildcard matcher supporting `*` (0 or more Unicode characters).
/// Operates on `char` slices so multi-byte UTF-8 theme names can never panic.
fn wildcard_match_chars(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while t < text.len() {
        if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star_idx = Some(p);
            match_idx = t;
            p += 1;
        } else if let Some(si) = star_idx {
            p = si + 1;
            match_idx += 1;
            t = match_idx;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Specificity class of a matching bracketed theme customization block (`"[Theme A][*Dark*]"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeBlockMatch {
    /// Matched via a wildcard pattern (e.g. `[*Dark*]`).
    Wildcard,
    /// Matched via an exact theme name (e.g. `[Default Dark Modern]` or `[A][Default Dark Modern]`).
    Exact,
}

/// Parse a bracketed customization selector key such as `"[Default Dark Modern]"`,
/// `"[Theme A][Theme B]"`, or `"[*Dark*][Monokai]"` and test whether it matches `theme_name`.
pub fn match_theme_customization_key(key: &str, theme_name: &str) -> Option<bool> {
    match classify_theme_customization_key(key, theme_name) {
        Some(ThemeBlockMatch::Exact) => Some(true),
        Some(ThemeBlockMatch::Wildcard) => Some(false),
        None => None,
    }
}

fn classify_theme_customization_key(key: &str, theme_name: &str) -> Option<ThemeBlockMatch> {
    classify_theme_customization_key_with_kind(key, theme_name, None)
}

fn classify_theme_customization_key_with_kind(
    key: &str,
    theme_name: &str,
    theme_kind: Option<ThemeKind>,
) -> Option<ThemeBlockMatch> {
    let trimmed = key.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    let norm_theme: Vec<char> = normalize_theme_key(theme_name).chars().collect();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;
    let mut best: Option<ThemeBlockMatch> = None;

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] != '[' {
            return None;
        }
        i += 1;
        let start = i;
        while i < chars.len() && chars[i] != ']' {
            if chars[i] == '[' {
                return None;
            }
            i += 1;
        }
        if i >= chars.len() || chars[i] != ']' {
            return None;
        }
        let segment: String = chars[start..i].iter().collect();
        i += 1;
        let norm_pat_str = normalize_theme_key(&segment);
        if norm_pat_str.is_empty() {
            continue;
        }
        let pat_chars: Vec<char> = norm_pat_str.chars().collect();
        if pat_chars.contains(&'*') {
            let kind_matches = match (norm_pat_str.as_str(), theme_kind) {
                ("*dark*", Some(ThemeKind::Dark)) => true,
                ("*light*", Some(ThemeKind::Light)) => true,
                ("*highcontrast*" | "*high contrast*" | "*hc*", Some(k))
                    if k.is_high_contrast() =>
                {
                    true
                }
                _ => false,
            };
            if (kind_matches || wildcard_match_chars(&pat_chars, &norm_theme)) && best.is_none() {
                best = Some(ThemeBlockMatch::Wildcard);
            }
        } else if pat_chars == norm_theme {
            best = Some(ThemeBlockMatch::Exact);
        }
    }

    best
}

fn token_shorthand_scopes(key: &str) -> Option<&'static [&'static str]> {
    match key {
        "comments" => Some(&["comment", "punctuation.definition.comment"]),
        "strings" => Some(&["string", "string.quoted"]),
        "keywords" => Some(&["keyword", "storage.type", "storage.modifier"]),
        "numbers" => Some(&["constant.numeric"]),
        "types" => Some(&[
            "entity.name.type",
            "entity.name.class",
            "support.type",
            "support.class",
        ]),
        "functions" => Some(&["entity.name.function", "support.function"]),
        "variables" => Some(&["variable", "entity.name.variable"]),
        _ => None,
    }
}

fn apply_token_customization_object(
    theme: &mut ColorTheme,
    obj: &serde_json::Map<String, serde_json::Value>,
) {
    // 1. Shorthand keys (comments, strings, keywords, numbers, types, functions, variables)
    for (key, value) in obj {
        if let Some(scopes) = token_shorthand_scopes(key) {
            let (foreground, font_style) = match value {
                serde_json::Value::String(hex) => (Some(hex.clone()), None),
                serde_json::Value::Object(settings) => (
                    settings
                        .get("foreground")
                        .and_then(|v| v.as_str())
                        .map(ToOwned::to_owned),
                    settings
                        .get("fontStyle")
                        .and_then(|v| v.as_str())
                        .map(ToOwned::to_owned),
                ),
                _ => continue,
            };
            if foreground.is_some() || font_style.is_some() {
                theme.token_colors.push(TokenColorRule {
                    name: Some(format!("customization.{key}")),
                    scope: scopes.iter().map(|s| (*s).to_string()).collect(),
                    foreground,
                    background: None,
                    font_style,
                });
            }
        }
    }

    // 2. Full `textMateRules` array
    if let Some(rules) = obj.get("textMateRules").and_then(|v| v.as_array()) {
        for raw_rule in rules {
            if let Ok(rt) = serde_json::from_value::<RawTokenColor>(raw_rule.clone()) {
                theme.token_colors.push(rt.into_rule());
            }
        }
    }
}

fn apply_semantic_customization_object(
    theme: &mut ColorTheme,
    obj: &serde_json::Map<String, serde_json::Value>,
) {
    if let Some(enabled) = obj.get("enabled").and_then(|v| v.as_bool()) {
        theme.semantic_highlighting = Some(enabled);
    }
    if let Some(rules) = obj.get("rules").and_then(|v| v.as_object()) {
        for (selector, val) in rules {
            if let Some(rule) = SemanticTokenColorRule::from_json_value(val) {
                theme.semantic_token_colors.insert(selector.clone(), rule);
            }
        }
    }
}

impl ColorTheme {
    pub fn is_semantic_highlighting_enabled(&self) -> bool {
        self.semantic_highlighting.unwrap_or(false)
    }

    /// Apply `workbench.colorCustomizations`: top-level `"token": "#hex"` entries, then matching
    /// wildcard blocks (`"[*Dark*]"`), then matching exact single/multi-theme blocks
    /// (`"[Theme A][Theme B]"`).
    pub fn with_customizations(&self, customizations: &serde_json::Value) -> ColorTheme {
        let mut theme = self.clone();
        let Some(map) = customizations.as_object() else {
            return theme;
        };
        // 1. Global top-level token overrides
        for (key, value) in map {
            if !key.trim_start().starts_with('[') {
                if let Some(color) = value.as_str() {
                    theme.colors.insert(key.clone(), color.to_string());
                }
            }
        }
        // 2. Wildcard theme blocks (`[*Dark*]`, `[*Light*]`, `[Solarized*]`)
        for (key, value) in map {
            if classify_theme_customization_key_with_kind(key, &self.name, Some(self.kind))
                == Some(ThemeBlockMatch::Wildcard)
            {
                if let Some(block) = value.as_object() {
                    for (token, color) in block {
                        if let Some(color) = color.as_str() {
                            theme.colors.insert(token.clone(), color.to_string());
                        }
                    }
                }
            }
        }
        // 3. Exact single or multi-theme blocks (`[Theme A]`, `[Theme A][Theme B]`)
        for (key, value) in map {
            if classify_theme_customization_key_with_kind(key, &self.name, Some(self.kind))
                == Some(ThemeBlockMatch::Exact)
            {
                if let Some(block) = value.as_object() {
                    for (token, color) in block {
                        if let Some(color) = color.as_str() {
                            theme.colors.insert(token.clone(), color.to_string());
                        }
                    }
                }
            }
        }
        theme
    }

    /// Apply `editor.tokenColorCustomizations` (shorthands + `textMateRules`, supporting
    /// global entries, wildcard `"[*Dark*]"` blocks, and multi-theme `"[A][B]"` blocks).
    pub fn with_token_color_customizations(
        &self,
        customizations: &serde_json::Value,
    ) -> ColorTheme {
        let mut theme = self.clone();
        let Some(map) = customizations.as_object() else {
            return theme;
        };
        // 1. Global top-level shorthands + textMateRules
        apply_token_customization_object(&mut theme, map);
        // 2. Wildcard theme blocks
        for (key, value) in map {
            if classify_theme_customization_key_with_kind(key, &self.name, Some(self.kind))
                == Some(ThemeBlockMatch::Wildcard)
            {
                if let Some(block) = value.as_object() {
                    apply_token_customization_object(&mut theme, block);
                }
            }
        }
        // 3. Exact single/multi-theme blocks
        for (key, value) in map {
            if classify_theme_customization_key_with_kind(key, &self.name, Some(self.kind))
                == Some(ThemeBlockMatch::Exact)
            {
                if let Some(block) = value.as_object() {
                    apply_token_customization_object(&mut theme, block);
                }
            }
        }
        theme
    }

    /// Apply `editor.semanticTokenColorCustomizations` (`enabled` + `rules`, supporting
    /// global entries, wildcard `"[*Dark*]"` blocks, and multi-theme `"[A][B]"` blocks).
    pub fn with_semantic_token_color_customizations(
        &self,
        customizations: &serde_json::Value,
    ) -> ColorTheme {
        let mut theme = self.clone();
        let Some(map) = customizations.as_object() else {
            return theme;
        };
        // 1. Global top-level `enabled` + `rules`
        apply_semantic_customization_object(&mut theme, map);
        // 2. Wildcard theme blocks
        for (key, value) in map {
            if classify_theme_customization_key_with_kind(key, &self.name, Some(self.kind))
                == Some(ThemeBlockMatch::Wildcard)
            {
                if let Some(block) = value.as_object() {
                    apply_semantic_customization_object(&mut theme, block);
                }
            }
        }
        // 3. Exact single/multi-theme blocks
        for (key, value) in map {
            if classify_theme_customization_key_with_kind(key, &self.name, Some(self.kind))
                == Some(ThemeBlockMatch::Exact)
            {
                if let Some(block) = value.as_object() {
                    apply_semantic_customization_object(&mut theme, block);
                }
            }
        }
        theme
    }

    /// Apply all three VS Code theme customization settings in sequence:
    /// `workbench.colorCustomizations`, `editor.tokenColorCustomizations`, and
    /// `editor.semanticTokenColorCustomizations`.
    pub fn with_all_customizations(
        &self,
        color_customizations: Option<&serde_json::Value>,
        token_customizations: Option<&serde_json::Value>,
        semantic_customizations: Option<&serde_json::Value>,
    ) -> ColorTheme {
        let mut theme = self.clone();
        if let Some(cc) = color_customizations {
            theme = theme.with_customizations(cc);
        }
        if let Some(tc) = token_customizations {
            theme = theme.with_token_color_customizations(tc);
        }
        if let Some(sc) = semantic_customizations {
            theme = theme.with_semantic_token_color_customizations(sc);
        }
        theme
    }

    /// Compile this theme's `tokenColors` into a spec-compliant VS Code / `vscode-textmate`
    /// [`TextMateThemeMatcher`] trie seeded with `editor.foreground` and `editor.background`.
    pub fn build_textmate_matcher(&self) -> TextMateThemeMatcher {
        let rules: Vec<TextMateRule> = self
            .token_colors
            .iter()
            .map(|r| TextMateRule {
                scopes: r.scope.clone(),
                foreground: r.foreground.clone(),
                background: r.background.clone(),
                font_style: r.font_style.clone(),
            })
            .collect();
        let default_fg = self.colors.get("editor.foreground").map(String::as_str);
        let default_bg = self.colors.get("editor.background").map(String::as_str);
        TextMateThemeMatcher::with_defaults(&rules, default_fg, default_bg)
    }

    /// Compile this theme's `semanticTokenColors` into a VS Code [`SemanticTokenMatcher`].
    pub fn build_semantic_matcher(&self) -> SemanticTokenMatcher {
        let mut entries: Vec<(&String, &SemanticTokenColorRule)> =
            self.semantic_token_colors.iter().collect();
        // Deterministic ordering so equal-specificity rules resolve identically across runs.
        entries.sort_by_key(|(a, _)| *a);
        let rules: Vec<SemanticTokenRule> = entries
            .into_iter()
            .map(|(selector, rule)| SemanticTokenRule {
                selector: selector.clone(),
                style: SemanticTokenStyle {
                    foreground: rule.foreground.clone(),
                    font_style: rule.font_style.clone(),
                    bold: rule.bold,
                    italic: rule.italic,
                    underline: rule.underline,
                    strikethrough: rule.strikethrough,
                },
            })
            .collect();
        SemanticTokenMatcher::new(&rules)
    }

    /// Match an outermost-to-innermost TextMate scope stack using spec-compliant specificity,
    /// descendant chains, `-` exclusions, last-wins tie-breaking, `background`, and `fontStyle`.
    pub fn match_token_scopes<S: AsRef<str>>(&self, scope_stack: &[S]) -> ResolvedTokenStyle {
        self.build_textmate_matcher().match_scope_stack(scope_stack)
    }

    /// Match a scope stack without seeding from theme/editor defaults (for semantic fallback probing).
    pub fn match_token_scopes_without_defaults<S: AsRef<str>>(
        &self,
        scope_stack: &[S],
    ) -> ResolvedTokenStyle {
        self.build_textmate_matcher()
            .match_scope_stack_without_defaults(scope_stack)
    }

    /// Match a whitespace-separated TextMate scope stack string.
    pub fn match_token_scope_str(&self, scopes: &str) -> ResolvedTokenStyle {
        self.build_textmate_matcher().match_scope_str(scopes)
    }

    /// Resolve a semantic token `(token_type, modifiers, language)` using `semanticTokenColors`
    /// with automatic fallback to TextMate `scopesToProbe` via `match_scope_stack_without_defaults`.
    pub fn match_semantic_token<S: AsRef<str>>(
        &self,
        token_type: &str,
        modifiers: &[S],
        language: &str,
    ) -> ResolvedSemanticStyle {
        let tm_matcher = self.build_textmate_matcher();
        let sem_matcher = self.build_semantic_matcher();
        sem_matcher.match_token_with_textmate_fallback(token_type, modifiers, language, &tm_matcher)
    }

    /// Resolve a semantic token overlaid on top of a base TextMate scope stack, preserving
    /// contextual TextMate foreground/background/fontStyle for properties not set by semantic rules
    /// and probing VS Code's `scopesToProbe` fallback when no explicit semantic rule (or no
    /// contextual TextMate foreground) matched.
    pub fn match_semantic_token_over_textmate<S: AsRef<str>, B: AsRef<str>>(
        &self,
        token_type: &str,
        modifiers: &[S],
        language: &str,
        base_scopes: &[B],
    ) -> ResolvedTokenStyle {
        let tm_matcher = self.build_textmate_matcher();
        let base = tm_matcher.match_scope_stack(base_scopes);
        if !self.is_semantic_highlighting_enabled() && self.semantic_token_colors.is_empty() {
            return base;
        }
        let sem_matcher = self.build_semantic_matcher();
        let mut explicit = sem_matcher.match_token(token_type, modifiers, language);
        let explicit_matched = explicit.foreground.is_some() || explicit.to_font_style().is_some();
        if !explicit_matched {
            let probed = sem_matcher
                .match_token_with_textmate_fallback(token_type, modifiers, language, &tm_matcher);
            return probed.apply_over(&base);
        }
        if explicit.foreground.is_none()
            && tm_matcher
                .match_scope_stack_without_defaults(base_scopes)
                .foreground
                .is_none()
        {
            let probed = sem_matcher
                .match_token_with_textmate_fallback(token_type, modifiers, language, &tm_matcher);
            explicit.foreground = probed.foreground;
        }
        explicit.apply_over(&base)
    }
}

#[derive(Debug, Deserialize)]
struct RawThemeJson {
    name: Option<String>,
    include: Option<String>,
    #[serde(rename = "type")]
    theme_type: Option<String>,
    colors: Option<HashMap<String, serde_json::Value>>,
    #[serde(rename = "tokenColors")]
    token_colors: Option<Vec<RawTokenColor>>,
    #[serde(rename = "semanticHighlighting")]
    semantic_highlighting: Option<bool>,
    #[serde(rename = "semanticTokenColors")]
    semantic_token_colors: Option<HashMap<String, serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct RawTokenColor {
    name: Option<String>,
    scope: Option<RawScope>,
    settings: RawTokenSettings,
}

impl RawTokenColor {
    fn into_rule(self) -> TokenColorRule {
        let scopes = match self.scope {
            Some(RawScope::Single(s)) => s
                .split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect(),
            Some(RawScope::Multiple(vec)) => vec,
            None => Vec::new(),
        };
        TokenColorRule {
            name: self.name,
            scope: scopes,
            foreground: self.settings.foreground,
            background: self.settings.background,
            font_style: self.settings.font_style,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawScope {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct RawTokenSettings {
    foreground: Option<String>,
    background: Option<String>,
    #[serde(rename = "fontStyle")]
    font_style: Option<String>,
}

/// Font source entry inside a VS Code icon theme's `"fonts"` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconFontSource {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub format: Option<String>,
}

/// Custom icon font declaration inside a File Icon Theme or Product Icon Theme JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconFontDefinition {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub src: Vec<IconFontSource>,
    #[serde(default)]
    pub weight: Option<String>,
    #[serde(default)]
    pub style: Option<String>,
    #[serde(default)]
    pub size: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconDefinition {
    #[serde(default)]
    pub icon_path: Option<String>,
    #[serde(default)]
    pub font_character: Option<String>,
    #[serde(default)]
    pub font_color: Option<String>,
    #[serde(default)]
    pub font_id: Option<String>,
    #[serde(default)]
    pub font_size: Option<String>,
}

impl IconDefinition {
    /// Decode `fontCharacter` (either a literal character or a `\\E023` escape).
    pub fn glyph(&self) -> Option<char> {
        decode_font_character(self.font_character.as_deref()?)
    }
}

/// Decode a VS Code `fontCharacter` string (e.g. `"\\E023"`, `"\\eb01"`, or a literal char).
pub fn decode_font_character(raw: &str) -> Option<char> {
    match raw.strip_prefix('\\') {
        Some(hex) => u32::from_str_radix(hex.trim(), 16)
            .ok()
            .and_then(char::from_u32),
        None => raw.chars().next(),
    }
}

/// Theme-kind specific association overrides (`"light"` and `"highContrast"` blocks in `iconTheme.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconThemeOverrides {
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub folder_expanded: Option<String>,
    #[serde(default)]
    pub root_folder: Option<String>,
    #[serde(default)]
    pub root_folder_expanded: Option<String>,
    #[serde(default)]
    pub file_extensions: HashMap<String, String>,
    #[serde(default)]
    pub file_names: HashMap<String, String>,
    #[serde(default)]
    pub folder_names: HashMap<String, String>,
    #[serde(default)]
    pub folder_names_expanded: HashMap<String, String>,
    #[serde(default)]
    pub language_ids: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IconTheme {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub base_dir: Option<String>,
    #[serde(default)]
    pub fonts: Vec<IconFontDefinition>,
    #[serde(default)]
    pub icon_definitions: HashMap<String, IconDefinition>,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub folder_expanded: Option<String>,
    #[serde(default)]
    pub root_folder: Option<String>,
    #[serde(default)]
    pub root_folder_expanded: Option<String>,
    #[serde(default)]
    pub file_extensions: HashMap<String, String>,
    #[serde(default)]
    pub file_names: HashMap<String, String>,
    #[serde(default)]
    pub folder_names: HashMap<String, String>,
    #[serde(default)]
    pub folder_names_expanded: HashMap<String, String>,
    #[serde(default)]
    pub language_ids: HashMap<String, String>,
    #[serde(default)]
    pub light: Option<IconThemeOverrides>,
    #[serde(default)]
    pub high_contrast: Option<IconThemeOverrides>,
    #[serde(default)]
    pub hides_explorer_arrows: bool,
    #[serde(default)]
    pub show_language_mode_icons: Option<bool>,
}

fn lookup_file_extension(
    file_extensions: &HashMap<String, String>,
    lower_name: &str,
) -> Option<String> {
    let mut rest = lower_name;
    while let Some((_, tail)) = rest.split_once('.') {
        if let Some(id) = file_extensions.get(tail) {
            return Some(id.clone());
        }
        rest = tail;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn lookup_folder_in_maps(
    folder_names: &HashMap<String, String>,
    folder_names_expanded: &HashMap<String, String>,
    folder: Option<&String>,
    folder_expanded: Option<&String>,
    root_folder: Option<&String>,
    root_folder_expanded: Option<&String>,
    base_name: &str,
    lower: &str,
    expanded: bool,
    is_root: bool,
) -> Option<String> {
    if is_root {
        if expanded {
            folder_names_expanded
                .get(base_name)
                .or_else(|| folder_names_expanded.get(lower))
                .or_else(|| folder_names.get(base_name))
                .or_else(|| folder_names.get(lower))
                .or(root_folder_expanded)
                .or(root_folder)
                .or(folder_expanded)
                .or(folder)
                .cloned()
        } else {
            folder_names
                .get(base_name)
                .or_else(|| folder_names.get(lower))
                .or(root_folder)
                .or(folder)
                .cloned()
        }
    } else if expanded {
        folder_names_expanded
            .get(base_name)
            .or_else(|| folder_names_expanded.get(lower))
            .or_else(|| folder_names.get(base_name))
            .or_else(|| folder_names.get(lower))
            .or(folder_expanded)
            .or(folder)
            .cloned()
    } else {
        folder_names
            .get(base_name)
            .or_else(|| folder_names.get(lower))
            .or(folder)
            .cloned()
    }
}

impl IconTheme {
    /// The built-in `vs-seti` theme (glyphs from the bundled `seti` font).
    pub fn builtin_seti() -> IconTheme {
        ThemeService::parse_icon_theme_json(
            "vs-seti",
            "Seti (Visual Studio Code)",
            None,
            EMBEDDED_SETI_ICON_THEME_JSON,
        )
        .unwrap_or_default()
    }

    /// The built-in `vs-minimal` theme (minimal monochrome SVG file and folder icons with
    /// dark/light/highContrast overrides, matching VS Code's Minimal icon theme).
    pub fn builtin_minimal() -> IconTheme {
        let mut defs = HashMap::new();
        defs.insert(
            "_file_dark".to_string(),
            IconDefinition {
                icon_path: Some("minimal://file-dark.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_file_light".to_string(),
            IconDefinition {
                icon_path: Some("minimal://file-light.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_file_hc".to_string(),
            IconDefinition {
                icon_path: Some("minimal://file-hc.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_folder_dark".to_string(),
            IconDefinition {
                icon_path: Some("minimal://folder-dark.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_folder_open_dark".to_string(),
            IconDefinition {
                icon_path: Some("minimal://folder-open-dark.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_folder_light".to_string(),
            IconDefinition {
                icon_path: Some("minimal://folder-light.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_folder_open_light".to_string(),
            IconDefinition {
                icon_path: Some("minimal://folder-open-light.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_root_folder_dark".to_string(),
            IconDefinition {
                icon_path: Some("minimal://root-folder-dark.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_root_folder_open_dark".to_string(),
            IconDefinition {
                icon_path: Some("minimal://root-folder-open-dark.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_root_folder_light".to_string(),
            IconDefinition {
                icon_path: Some("minimal://root-folder-light.svg".to_string()),
                ..Default::default()
            },
        );
        defs.insert(
            "_root_folder_open_light".to_string(),
            IconDefinition {
                icon_path: Some("minimal://root-folder-open-light.svg".to_string()),
                ..Default::default()
            },
        );
        IconTheme {
            id: "vs-minimal".to_string(),
            label: "Minimal (Visual Studio Code)".to_string(),
            base_dir: None,
            fonts: Vec::new(),
            icon_definitions: defs,
            file: Some("_file_dark".to_string()),
            folder: Some("_folder_dark".to_string()),
            folder_expanded: Some("_folder_open_dark".to_string()),
            root_folder: Some("_root_folder_dark".to_string()),
            root_folder_expanded: Some("_root_folder_open_dark".to_string()),
            file_extensions: HashMap::new(),
            file_names: HashMap::new(),
            folder_names: HashMap::new(),
            folder_names_expanded: HashMap::new(),
            language_ids: HashMap::new(),
            light: Some(IconThemeOverrides {
                file: Some("_file_light".to_string()),
                folder: Some("_folder_light".to_string()),
                folder_expanded: Some("_folder_open_light".to_string()),
                root_folder: Some("_root_folder_light".to_string()),
                root_folder_expanded: Some("_root_folder_open_light".to_string()),
                ..Default::default()
            }),
            high_contrast: Some(IconThemeOverrides {
                file: Some("_file_hc".to_string()),
                ..Default::default()
            }),
            hides_explorer_arrows: false,
            show_language_mode_icons: None,
        }
    }

    /// Returns `true` when this icon theme defines any folder or root-folder icons.
    pub fn has_folder_icons(&self) -> bool {
        let base = self.folder.is_some()
            || self.folder_expanded.is_some()
            || self.root_folder.is_some()
            || self.root_folder_expanded.is_some()
            || !self.folder_names.is_empty()
            || !self.folder_names_expanded.is_empty();
        let in_override = |ov: &IconThemeOverrides| {
            ov.folder.is_some()
                || ov.folder_expanded.is_some()
                || ov.root_folder.is_some()
                || ov.root_folder_expanded.is_some()
                || !ov.folder_names.is_empty()
                || !ov.folder_names_expanded.is_empty()
        };
        base || self.light.as_ref().is_some_and(in_override)
            || self.high_contrast.as_ref().is_some_and(in_override)
    }

    /// Look up a font definition declared in `"fonts"` by optional `font_id` (falling back
    /// to the first declared font when `font_id` is `None`, matching VS Code's icon theme spec).
    pub fn font_definition(&self, font_id: Option<&str>) -> Option<&IconFontDefinition> {
        match font_id {
            Some(id) => self
                .fonts
                .iter()
                .find(|f| f.id.eq_ignore_ascii_case(id))
                .or_else(|| self.fonts.first()),
            None => self.fonts.first(),
        }
    }

    /// Safely resolve a relative `iconPath` (or font `src.path`) against `self.base_dir`.
    /// Rejects rooted/absolute paths to prevent untrusted themes from reading arbitrary files.
    pub fn resolve_asset_path(&self, rel_path: &str) -> Option<PathBuf> {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() || !ThemeService::is_safe_relative_include(trimmed) {
            return None;
        }
        let base = self.base_dir.as_deref()?;
        Some(Path::new(base).join(trimmed))
    }

    /// Icon id and definition for a file using default (Dark) associations:
    /// file name, then longest extension, then language id, then theme default.
    pub fn resolve_file(
        &self,
        file_name: &str,
        language_id: Option<&str>,
    ) -> Option<(String, Option<&IconDefinition>)> {
        self.resolve_file_for_kind(file_name, language_id, ThemeKind::Dark)
    }

    /// Icon id and definition for a file honoring `light` and `highContrast` overrides for `kind`.
    pub fn resolve_file_for_kind(
        &self,
        file_name: &str,
        language_id: Option<&str>,
        kind: ThemeKind,
    ) -> Option<(String, Option<&IconDefinition>)> {
        let base_name = Path::new(file_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file_name);
        let lower = base_name.to_ascii_lowercase();
        let derived = lower
            .rsplit_once('.')
            .map(|(_, ext)| rustcode_base::map_ext_to_lang_id(ext));
        let eff_lang = language_id.or(derived.as_deref());

        let mut layers: Vec<&IconThemeOverrides> = Vec::with_capacity(2);
        match kind {
            ThemeKind::HighContrast => {
                if let Some(hc) = &self.high_contrast {
                    layers.push(hc);
                }
            }
            ThemeKind::HighContrastLight => {
                if let Some(hc) = &self.high_contrast {
                    layers.push(hc);
                }
                if let Some(light) = &self.light {
                    layers.push(light);
                }
            }
            ThemeKind::Light => {
                if let Some(light) = &self.light {
                    layers.push(light);
                }
            }
            ThemeKind::Dark => {}
        }

        // Check in VS Code precedence order across active override layers then base:
        // 1. fileNames, 2. longest fileExtensions, 3. languageIds, 4. default `file`.
        let icon_id = layers
            .iter()
            .find_map(|ov| {
                ov.file_names
                    .get(base_name)
                    .or_else(|| ov.file_names.get(&lower))
                    .cloned()
            })
            .or_else(|| {
                self.file_names
                    .get(base_name)
                    .or_else(|| self.file_names.get(&lower))
                    .cloned()
            })
            .or_else(|| {
                layers
                    .iter()
                    .find_map(|ov| lookup_file_extension(&ov.file_extensions, &lower))
            })
            .or_else(|| lookup_file_extension(&self.file_extensions, &lower))
            .or_else(|| {
                eff_lang.and_then(|lang| {
                    layers
                        .iter()
                        .find_map(|ov| ov.language_ids.get(lang).cloned())
                        .or_else(|| self.language_ids.get(lang).cloned())
                })
            })
            .or_else(|| layers.iter().find_map(|ov| ov.file.clone()))
            .or_else(|| self.file.clone())?;

        let def = if kind.is_light() && !icon_id.ends_with("_light") {
            self.icon_definitions
                .get(&format!("{icon_id}_light"))
                .or_else(|| self.icon_definitions.get(&icon_id))
        } else {
            self.icon_definitions.get(&icon_id)
        };
        Some((icon_id, def))
    }

    /// Icon id and definition for a folder (regular or root, collapsed or expanded), honoring
    /// `light` and `highContrast` overrides for `kind`.
    pub fn resolve_folder_for_kind(
        &self,
        folder_name: &str,
        expanded: bool,
        is_root: bool,
        kind: ThemeKind,
    ) -> Option<(String, Option<&IconDefinition>)> {
        let base_name = Path::new(folder_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(folder_name);
        let lower = base_name.to_ascii_lowercase();

        let mut layers: Vec<&IconThemeOverrides> = Vec::with_capacity(2);
        match kind {
            ThemeKind::HighContrast => {
                if let Some(hc) = &self.high_contrast {
                    layers.push(hc);
                }
            }
            ThemeKind::HighContrastLight => {
                if let Some(hc) = &self.high_contrast {
                    layers.push(hc);
                }
                if let Some(light) = &self.light {
                    layers.push(light);
                }
            }
            ThemeKind::Light => {
                if let Some(light) = &self.light {
                    layers.push(light);
                }
            }
            ThemeKind::Dark => {}
        }

        // Named folder matches take precedence across layers before generic folder defaults.
        let named_id = if expanded {
            layers
                .iter()
                .find_map(|ov| {
                    ov.folder_names_expanded
                        .get(base_name)
                        .or_else(|| ov.folder_names_expanded.get(&lower))
                        .cloned()
                })
                .or_else(|| {
                    self.folder_names_expanded
                        .get(base_name)
                        .or_else(|| self.folder_names_expanded.get(&lower))
                        .cloned()
                })
                .or_else(|| {
                    layers.iter().find_map(|ov| {
                        ov.folder_names
                            .get(base_name)
                            .or_else(|| ov.folder_names.get(&lower))
                            .cloned()
                    })
                })
                .or_else(|| {
                    self.folder_names
                        .get(base_name)
                        .or_else(|| self.folder_names.get(&lower))
                        .cloned()
                })
        } else {
            layers
                .iter()
                .find_map(|ov| {
                    ov.folder_names
                        .get(base_name)
                        .or_else(|| ov.folder_names.get(&lower))
                        .cloned()
                })
                .or_else(|| {
                    self.folder_names
                        .get(base_name)
                        .or_else(|| self.folder_names.get(&lower))
                        .cloned()
                })
        };

        let icon_id = named_id.or_else(|| {
            layers
                .iter()
                .find_map(|ov| {
                    lookup_folder_in_maps(
                        &ov.folder_names,
                        &ov.folder_names_expanded,
                        ov.folder.as_ref(),
                        ov.folder_expanded.as_ref(),
                        ov.root_folder.as_ref(),
                        ov.root_folder_expanded.as_ref(),
                        base_name,
                        &lower,
                        expanded,
                        is_root,
                    )
                })
                .or_else(|| {
                    lookup_folder_in_maps(
                        &self.folder_names,
                        &self.folder_names_expanded,
                        self.folder.as_ref(),
                        self.folder_expanded.as_ref(),
                        self.root_folder.as_ref(),
                        self.root_folder_expanded.as_ref(),
                        base_name,
                        &lower,
                        expanded,
                        is_root,
                    )
                })
        })?;

        let def = self.icon_definitions.get(&icon_id);
        Some((icon_id, def))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductIconDefinition {
    #[serde(default)]
    pub font_character: Option<String>,
    #[serde(default)]
    pub font_id: Option<String>,
}

impl ProductIconDefinition {
    /// Decode `fontCharacter` (either a literal character or a `\\E023` escape).
    pub fn glyph(&self) -> Option<char> {
        decode_font_character(self.font_character.as_deref()?)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductIconTheme {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub base_dir: Option<String>,
    #[serde(default)]
    pub fonts: Vec<IconFontDefinition>,
    #[serde(default)]
    pub icon_definitions: HashMap<String, ProductIconDefinition>,
}

impl ProductIconTheme {
    /// Look up a declared product icon font definition by optional `font_id`.
    pub fn font_definition(&self, font_id: Option<&str>) -> Option<&IconFontDefinition> {
        match font_id {
            Some(id) => self
                .fonts
                .iter()
                .find(|f| f.id.eq_ignore_ascii_case(id))
                .or_else(|| self.fonts.first()),
            None => self.fonts.first(),
        }
    }

    /// Resolve a product icon override for `icon_id`, returning `(glyph, optional_custom_font_id)`.
    pub fn resolve_glyph(&self, icon_id: &str) -> Option<(char, Option<String>)> {
        let def = self.icon_definitions.get(icon_id)?;
        let glyph = def.glyph()?;
        let font_id = def
            .font_id
            .clone()
            .or_else(|| self.fonts.first().map(|f| f.id.clone()).filter(|s| !s.is_empty()));
        Some((glyph, font_id))
    }

    /// Safely resolve a relative font file path declared in `fonts` against `self.base_dir`.
    pub fn resolve_font_asset_path(&self, rel_path: &str) -> Option<PathBuf> {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() || !ThemeService::is_safe_relative_include(trimmed) {
            return None;
        }
        let base = self.base_dir.as_deref()?;
        Some(Path::new(base).join(trimmed))
    }
}

#[derive(Clone)]
pub struct ThemeService {
    current_theme: ColorTheme,
    themes: HashMap<String, ColorTheme>,
    aliases: HashMap<String, String>,
    icon_themes: HashMap<String, IconTheme>,
    active_icon_theme_id: Option<String>,
    product_icon_themes: HashMap<String, ProductIconTheme>,
    active_product_icon_theme_id: Option<String>,
    previous_non_hc_theme: Option<String>,
}

impl Default for ThemeService {
    fn default() -> Self {
        Self::new()
    }
}

impl ThemeService {
    pub fn new() -> Self {
        let mut svc = Self {
            current_theme: Self::default_dark_theme(),
            themes: HashMap::new(),
            aliases: HashMap::new(),
            icon_themes: HashMap::new(),
            active_icon_theme_id: Some("vs-seti".to_string()),
            product_icon_themes: HashMap::new(),
            active_product_icon_theme_id: Some("Default".to_string()),
            previous_non_hc_theme: None,
        };
        let _ = svc.register_builtin_themes(None);
        // VS Code starts on its default dark theme until `workbench.colorTheme` is applied.
        if let Some(default_theme) = svc.get_theme(DEFAULT_DARK_COLOR_THEME).cloned() {
            svc.current_theme = default_theme;
        }
        svc.register_builtin_icon_themes();
        svc
    }

    fn register_builtin_icon_themes(&mut self) {
        self.register_icon_theme(IconTheme::builtin_seti());
        self.register_icon_theme(IconTheme::builtin_minimal());

        let mut default_product = ProductIconTheme {
            id: "Default".to_string(),
            label: "Default".to_string(),
            base_dir: None,
            fonts: Vec::new(),
            icon_definitions: HashMap::new(),
        };
        for (id, ch) in [
            ("explorer-view-icon", "\u{EA7B}"),
            ("search-view-icon", "\u{EA6D}"),
            ("source-control-view-icon", "\u{EA68}"),
            ("debug-view-icon", "\u{EA87}"),
            ("extensions-view-icon", "\u{EAEE}"),
        ] {
            default_product.icon_definitions.insert(
                id.to_string(),
                ProductIconDefinition {
                    font_character: Some(ch.to_string()),
                    font_id: None,
                },
            );
        }
        self.register_product_icon_theme(default_product);
    }

    /// Compile a [`TextMateThemeMatcher`] for the currently active color theme.
    pub fn textmate_matcher(&self) -> TextMateThemeMatcher {
        self.current_theme.build_textmate_matcher()
    }

    /// Compile a [`SemanticTokenMatcher`] for the currently active color theme.
    pub fn semantic_matcher(&self) -> SemanticTokenMatcher {
        self.current_theme.build_semantic_matcher()
    }

    /// Resolve a TextMate scope stack against the currently active color theme.
    pub fn resolve_token_style<S: AsRef<str>>(&self, scope_stack: &[S]) -> ResolvedTokenStyle {
        self.current_theme.match_token_scopes(scope_stack)
    }

    /// Resolve a semantic token against the currently active color theme (with TextMate fallback).
    pub fn resolve_semantic_token_style<S: AsRef<str>>(
        &self,
        token_type: &str,
        modifiers: &[S],
        language: &str,
    ) -> ResolvedSemanticStyle {
        self.current_theme
            .match_semantic_token(token_type, modifiers, language)
    }

    pub fn current(&self) -> &ColorTheme {
        &self.current_theme
    }

    pub fn set_theme(&mut self, theme: ColorTheme) {
        self.register_theme(theme.clone());
        self.current_theme = theme;
    }

    pub fn register_theme(&mut self, theme: ColorTheme) {
        let key = normalize_theme_key(&theme.name);
        self.themes.insert(key, theme);
    }

    pub fn register_alias(&mut self, alias: &str, target_name: &str) {
        self.aliases.insert(
            normalize_theme_key(alias),
            normalize_theme_key(target_name),
        );
    }

    pub fn get_theme(&self, name_or_id: &str) -> Option<&ColorTheme> {
        let norm = normalize_theme_key(name_or_id);
        if let Some(theme) = self.themes.get(&norm) {
            return Some(theme);
        }
        if let Some(target_key) = self.aliases.get(&norm) {
            return self.themes.get(target_key);
        }
        None
    }

    pub fn registered_theme_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.themes.values().map(|t| t.name.clone()).collect();
        names.sort();
        names
    }

    pub fn set_theme_by_name(&mut self, name_or_id: &str) -> Result<&ColorTheme, String> {
        let found = self
            .get_theme(name_or_id)
            .cloned()
            .ok_or_else(|| format!("Theme not found: {}", name_or_id))?;
        self.current_theme = found;
        Ok(&self.current_theme)
    }

    /// Synchronize active themes with `workbench.colorTheme`, `workbench.iconTheme`,
    /// and `workbench.productIconTheme` from `ConfigurationService`.
    pub fn sync_with_configuration(
        &mut self,
        config: &ConfigurationService,
    ) -> Result<bool, String> {
        self.sync_with_configuration_and_os(config, detect_os_high_contrast())
    }

    /// Synchronize active themes with `ConfigurationService`, honoring `window.autoDetectHighContrast`
    /// when `os_high_contrast` is `true`.
    pub fn sync_with_configuration_and_os(
        &mut self,
        config: &ConfigurationService,
        os_high_contrast: bool,
    ) -> Result<bool, String> {
        self.sync_with_configuration_and_os_appearance(config, os_high_contrast, None)
    }

    /// Synchronize active themes with `ConfigurationService`, honoring both
    /// `window.autoDetectHighContrast` and `window.autoDetectColorScheme`
    /// (`workbench.preferredDarkColorTheme` / `workbench.preferredLightColorTheme`).
    pub fn sync_with_configuration_and_os_appearance(
        &mut self,
        config: &ConfigurationService,
        os_high_contrast: bool,
        os_is_dark: Option<bool>,
    ) -> Result<bool, String> {
        let Some(configured_theme) = config.get::<String>("workbench.colorTheme") else {
            return Ok(false);
        };
        let auto_color_scheme = config
            .get::<bool>("window.autoDetectColorScheme")
            .unwrap_or(false);
        let auto_hc = config
            .get::<bool>("window.autoDetectHighContrast")
            .unwrap_or(true);

        let base_theme_name = if auto_color_scheme {
            match os_is_dark {
                Some(true) => config
                    .get::<String>("workbench.preferredDarkColorTheme")
                    .filter(|name| self.get_theme(name).is_some())
                    .unwrap_or_else(|| configured_theme.clone()),
                Some(false) => config
                    .get::<String>("workbench.preferredLightColorTheme")
                    .filter(|name| self.get_theme(name).is_some())
                    .unwrap_or_else(|| configured_theme.clone()),
                None => configured_theme.clone(),
            }
        } else {
            configured_theme.clone()
        };

        if auto_hc && os_high_contrast {
            let base_kind = self
                .get_theme(&base_theme_name)
                .map(|t| t.kind)
                .unwrap_or(self.current_theme.kind);
            if !base_kind.is_high_contrast() {
                self.previous_non_hc_theme = Some(
                    self.get_theme(&base_theme_name)
                        .map(|t| t.name.clone())
                        .unwrap_or_else(|| base_theme_name.clone()),
                );
                let preferred = if base_kind.is_light() {
                    config
                        .get::<String>("workbench.preferredHighContrastLightColorTheme")
                        .unwrap_or_else(|| "Default High Contrast Light".to_string())
                } else {
                    config
                        .get::<String>("workbench.preferredHighContrastColorTheme")
                        .unwrap_or_else(|| "Default High Contrast".to_string())
                };
                if self.set_theme_by_name(&preferred).is_err() {
                    self.set_theme_by_name(&base_theme_name)?;
                }
            } else {
                self.set_theme_by_name(&base_theme_name)?;
            }
        } else {
            if let Some(t) = self.get_theme(&base_theme_name) {
                if !t.kind.is_high_contrast() {
                    self.previous_non_hc_theme = Some(t.name.clone());
                }
            }
            self.set_theme_by_name(&base_theme_name)?;
        }
        match config.get_value("workbench.iconTheme") {
            Some(serde_json::Value::Null) => {
                self.active_icon_theme_id = None;
            }
            Some(serde_json::Value::String(icon_theme)) => {
                let norm = normalize_theme_key(&icon_theme);
                if norm.is_empty() {
                    self.active_icon_theme_id = None;
                } else if self.icon_themes.contains_key(&norm) {
                    self.active_icon_theme_id = Some(norm);
                }
            }
            _ => {}
        }
        if let Some(prod_theme) = config.get::<String>("workbench.productIconTheme") {
            let norm = normalize_theme_key(&prod_theme);
            if self.product_icon_themes.contains_key(&norm) {
                self.active_product_icon_theme_id = Some(norm);
            }
        }
        Ok(true)
    }

    /// Toggle between the current normal color theme and the preferred High Contrast theme,
    /// updating `workbench.colorTheme` in `config` (User scope).
    pub fn toggle_high_contrast(
        &mut self,
        config: &ConfigurationService,
    ) -> Result<String, String> {
        let target_name = if self.current_theme.kind.is_high_contrast() {
            self.previous_non_hc_theme
                .clone()
                .filter(|prev| {
                    self.get_theme(prev)
                        .is_some_and(|t| !t.kind.is_high_contrast())
                })
                .unwrap_or_else(|| {
                    if self.current_theme.kind == ThemeKind::HighContrastLight {
                        DEFAULT_LIGHT_COLOR_THEME.to_string()
                    } else {
                        DEFAULT_DARK_COLOR_THEME.to_string()
                    }
                })
        } else {
            self.previous_non_hc_theme = Some(self.current_theme.name.clone());
            if self.current_theme.kind.is_light() {
                config
                    .get::<String>("workbench.preferredHighContrastLightColorTheme")
                    .unwrap_or_else(|| "Default High Contrast Light".to_string())
            } else {
                config
                    .get::<String>("workbench.preferredHighContrastColorTheme")
                    .unwrap_or_else(|| "Default High Contrast".to_string())
            }
        };

        self.set_theme_by_name(&target_name)?;
        let active_name = self.current_theme.name.clone();
        config.update(
            "workbench.colorTheme",
            serde_json::Value::String(active_name.clone()),
            ConfigurationTarget::User,
        )?;
        Ok(active_name)
    }

    pub fn register_icon_theme(&mut self, theme: IconTheme) {
        let key = normalize_theme_key(&theme.id);
        self.icon_themes.insert(key, theme);
    }

    pub fn active_icon_theme(&self) -> Option<&IconTheme> {
        self.active_icon_theme_id
            .as_deref()
            .and_then(|id| self.icon_themes.get(&normalize_theme_key(id)))
    }

    pub fn set_icon_theme(&mut self, id: &str) -> Result<&IconTheme, String> {
        let key = normalize_theme_key(id);
        if !self.icon_themes.contains_key(&key) {
            return Err(format!("Icon theme not found: {}", id));
        }
        self.active_icon_theme_id = Some(key.clone());
        Ok(self.icon_themes.get(&key).expect("verified key"))
    }

    pub fn clear_icon_theme(&mut self) {
        self.active_icon_theme_id = None;
    }

    pub fn get_icon_theme(&self, id: &str) -> Option<&IconTheme> {
        self.icon_themes.get(&normalize_theme_key(id))
    }

    pub fn registered_icon_theme_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.icon_themes.values().map(|t| t.id.clone()).collect();
        ids.sort();
        ids
    }

    pub fn registered_icon_themes(&self) -> Vec<&IconTheme> {
        let mut list: Vec<&IconTheme> = self.icon_themes.values().collect();
        list.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.id.cmp(&b.id)));
        list
    }

    pub fn registered_product_icon_themes(&self) -> Vec<&ProductIconTheme> {
        let mut list: Vec<&ProductIconTheme> = self.product_icon_themes.values().collect();
        list.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.id.cmp(&b.id)));
        list
    }

    pub fn registered_product_icon_theme_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .product_icon_themes
            .values()
            .map(|t| t.id.clone())
            .collect();
        ids.sort();
        ids
    }

    pub fn parse_icon_theme_json(
        id: impl Into<String>,
        label: impl Into<String>,
        base_dir: Option<&Path>,
        json_str: &str,
    ) -> Result<IconTheme, String> {
        let stripped = crate::configuration::strip_json_comments(json_str);
        let mut theme: IconTheme = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        theme.id = id.into();
        theme.label = label.into();
        theme.base_dir = base_dir.map(|p| p.to_string_lossy().to_string());
        Ok(theme)
    }

    pub fn load_icon_theme_from_disk(
        &mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        path: &Path,
    ) -> Result<IconTheme, String> {
        let content = std::fs::read_to_string(path).map_err(|err| {
            format!(
                "Failed to read icon theme file '{}': {}",
                path.display(),
                err
            )
        })?;
        let theme = Self::parse_icon_theme_json(id, label, path.parent(), &content)?;
        self.register_icon_theme(theme.clone());
        Ok(theme)
    }

    pub fn resolve_file_icon(
        &self,
        file_name: &str,
        language_id: Option<&str>,
    ) -> Option<(String, Option<&IconDefinition>)> {
        self.active_icon_theme()?
            .resolve_file_for_kind(file_name, language_id, self.current_theme.kind)
    }

    pub fn resolve_folder_icon(
        &self,
        folder_name: &str,
        expanded: bool,
    ) -> Option<(String, Option<&IconDefinition>)> {
        self.resolve_folder_icon_for_root(folder_name, expanded, false)
    }

    pub fn resolve_folder_icon_for_root(
        &self,
        folder_name: &str,
        expanded: bool,
        is_root: bool,
    ) -> Option<(String, Option<&IconDefinition>)> {
        self.active_icon_theme()?.resolve_folder_for_kind(
            folder_name,
            expanded,
            is_root,
            self.current_theme.kind,
        )
    }

    pub fn register_product_icon_theme(&mut self, theme: ProductIconTheme) {
        let key = normalize_theme_key(&theme.id);
        self.product_icon_themes.insert(key, theme);
    }

    pub fn active_product_icon_theme(&self) -> Option<&ProductIconTheme> {
        self.active_product_icon_theme_id
            .as_deref()
            .and_then(|id| self.product_icon_themes.get(&normalize_theme_key(id)))
    }

    pub fn set_product_icon_theme(&mut self, id: &str) -> Result<&ProductIconTheme, String> {
        let key = normalize_theme_key(id);
        if !self.product_icon_themes.contains_key(&key) {
            return Err(format!("Product icon theme not found: {}", id));
        }
        self.active_product_icon_theme_id = Some(key.clone());
        Ok(self.product_icon_themes.get(&key).expect("verified key"))
    }

    pub fn parse_product_icon_theme_json(
        id: impl Into<String>,
        label: impl Into<String>,
        json_str: &str,
    ) -> Result<ProductIconTheme, String> {
        Self::parse_product_icon_theme_json_with_base_dir(id, label, None, json_str)
    }

    pub fn parse_product_icon_theme_json_with_base_dir(
        id: impl Into<String>,
        label: impl Into<String>,
        base_dir: Option<&Path>,
        json_str: &str,
    ) -> Result<ProductIconTheme, String> {
        let stripped = crate::configuration::strip_json_comments(json_str);
        let mut theme: ProductIconTheme =
            serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        theme.id = id.into();
        theme.label = label.into();
        theme.base_dir = base_dir.map(|p| p.to_string_lossy().to_string());
        Ok(theme)
    }

    pub fn load_product_icon_theme_from_disk(
        &mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        path: &Path,
    ) -> Result<ProductIconTheme, String> {
        let content = std::fs::read_to_string(path).map_err(|err| {
            format!(
                "Failed to read product icon theme file '{}': {}",
                path.display(),
                err
            )
        })?;
        let theme = Self::parse_product_icon_theme_json_with_base_dir(
            id,
            label,
            path.parent(),
            &content,
        )?;
        self.register_product_icon_theme(theme.clone());
        Ok(theme)
    }

    pub fn resolve_product_icon(&self, icon_id: &str) -> Option<&ProductIconDefinition> {
        self.active_product_icon_theme()?
            .icon_definitions
            .get(icon_id)
    }

    /// Return the active [`ColorTheme`] with `workbench.colorCustomizations`,
    /// `editor.tokenColorCustomizations`, and `editor.semanticTokenColorCustomizations`
    /// applied from `config`.
    pub fn resolved_theme_for_config(&self, config: &ConfigurationService) -> ColorTheme {
        let color_cust = config.get::<serde_json::Value>("workbench.colorCustomizations");
        let token_cust = config.get::<serde_json::Value>("editor.tokenColorCustomizations");
        let semantic_cust =
            config.get::<serde_json::Value>("editor.semanticTokenColorCustomizations");
        self.current_theme.with_all_customizations(
            color_cust.as_ref(),
            token_cust.as_ref(),
            semantic_cust.as_ref(),
        )
    }

    /// Load a VS Code theme JSON/JSONC file from disk (recursively resolving cycle-safe
    /// relative `include` inheritance chains), register it, and return it.
    pub fn load_theme_from_disk(&mut self, path: &Path) -> Result<ColorTheme, String> {
        let mut visited = HashSet::new();
        let theme = Self::load_theme_file_recursive(path, &mut visited, 0)?;
        self.register_theme(theme.clone());
        Ok(theme)
    }

    fn normalize_visit_key(path: &Path) -> String {
        std::fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .to_ascii_lowercase()
    }

    fn parse_theme_kind(raw_type: Option<&str>) -> Option<ThemeKind> {
        match raw_type {
            Some("light") => Some(ThemeKind::Light),
            Some("hcLight") | Some("hc-light") => Some(ThemeKind::HighContrastLight),
            Some("hc") | Some("hcDark") | Some("hc-black") => Some(ThemeKind::HighContrast),
            Some("dark") => Some(ThemeKind::Dark),
            _ => None,
        }
    }

    fn merge_raw_onto_parent(parent: Option<ColorTheme>, raw: RawThemeJson) -> ColorTheme {
        let mut colors = parent
            .as_ref()
            .map(|p| p.colors.clone())
            .unwrap_or_default();
        if let Some(child_colors) = raw.colors {
            for (k, v) in child_colors {
                match v {
                    serde_json::Value::String(hex) => {
                        colors.insert(k, hex);
                    }
                    serde_json::Value::Null => {
                        colors.remove(&k);
                    }
                    _ => {}
                }
            }
        }

        let mut token_colors = parent
            .as_ref()
            .map(|p| p.token_colors.clone())
            .unwrap_or_default();
        if let Some(raw_tokens) = raw.token_colors {
            for rt in raw_tokens {
                token_colors.push(rt.into_rule());
            }
        }

        let mut semantic_token_colors = parent
            .as_ref()
            .map(|p| p.semantic_token_colors.clone())
            .unwrap_or_default();
        if let Some(raw_sem) = raw.semantic_token_colors {
            for (selector, val) in raw_sem {
                if let Some(rule) = SemanticTokenColorRule::from_json_value(&val) {
                    semantic_token_colors.insert(selector, rule);
                }
            }
        }

        let semantic_highlighting = raw
            .semantic_highlighting
            .or_else(|| parent.as_ref().and_then(|p| p.semantic_highlighting));

        let kind = Self::parse_theme_kind(raw.theme_type.as_deref())
            .or_else(|| parent.as_ref().map(|p| p.kind))
            .unwrap_or(ThemeKind::Dark);

        let name = raw
            .name
            .or_else(|| parent.map(|p| p.name))
            .unwrap_or_else(|| "Custom Theme".to_string());

        ColorTheme {
            name,
            kind,
            colors,
            token_colors,
            semantic_highlighting,
            semantic_token_colors,
        }
    }

    fn is_safe_relative_include(include_rel: &str) -> bool {
        let trimmed = include_rel.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
            return false;
        }
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return false;
        }
        let path = Path::new(trimmed);
        if path.is_absolute() {
            return false;
        }
        !path.components().any(|c| {
            matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Prefix(_)
            )
        })
    }

    fn load_theme_file_recursive(
        path: &Path,
        visited: &mut HashSet<String>,
        depth: usize,
    ) -> Result<ColorTheme, String> {
        const MAX_INCLUDE_DEPTH: usize = 16;
        let visit_key = Self::normalize_visit_key(path);
        visited.insert(visit_key);

        let content = std::fs::read_to_string(path).map_err(|err| {
            format!("Failed to read theme file '{}': {}", path.display(), err)
        })?;
        let stripped = crate::configuration::strip_json_comments(&content);
        let raw: RawThemeJson = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;

        let parent = if let Some(include_rel) = raw.include.as_deref() {
            if depth < MAX_INCLUDE_DEPTH && Self::is_safe_relative_include(include_rel) {
                let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
                let include_path: PathBuf = base_dir.join(include_rel);
                let inc_key = Self::normalize_visit_key(&include_path);
                if visited.contains(&inc_key) {
                    None
                } else if include_path.is_file() {
                    Some(Self::load_theme_file_recursive(
                        &include_path,
                        visited,
                        depth + 1,
                    )?)
                } else if let Some(embedded) = lookup_embedded_theme_by_include(include_rel) {
                    let embed_key = format!("embedded:{}", include_rel.to_ascii_lowercase());
                    if visited.contains(&embed_key) {
                        None
                    } else {
                        visited.insert(embed_key);
                        Some(Self::parse_theme_json_recursive(
                            embedded,
                            visited,
                            depth + 1,
                            &mut |rel| {
                                lookup_embedded_theme_by_include(rel)
                                    .map(ToOwned::to_owned)
                                    .ok_or_else(|| format!("Theme include not found: {rel}"))
                            },
                        )?)
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        Ok(Self::merge_raw_onto_parent(parent, raw))
    }

    /// Load `file` from `dir` when it exists there, else register the embedded copy.
    fn load_or_embed(
        &mut self,
        dir: Option<&Path>,
        file: &str,
        embedded: &str,
    ) -> Result<ColorTheme, String> {
        match dir.map(|d| d.join(file)) {
            Some(path) if path.is_file() => self.load_theme_from_disk(&path),
            _ => {
                let parsed = Self::parse_theme_json(embedded)?;
                self.register_theme(parsed.clone());
                Ok(parsed)
            }
        }
    }

    /// Register all built-in VS Code color themes from `themes_dir` (if provided and files exist),
    /// falling back to `resources/default-themes`, `resources/themes`, or embedded definitions.
    pub fn register_builtin_themes(&mut self, themes_dir: Option<&Path>) -> Result<(), String> {
        let fallback_dir = Path::new("resources").join("default-themes");
        let hc_fallback_dir = Path::new("resources").join("themes");
        let dir_opt = themes_dir.or_else(|| fallback_dir.is_dir().then_some(fallback_dir.as_path()));
        let hc_dir_opt =
            themes_dir.or_else(|| hc_fallback_dir.is_dir().then_some(hc_fallback_dir.as_path()));

        let dark_vs = self.load_or_embed(dir_opt, "dark_vs.json", EMBEDDED_DARK_VS_JSON)?;
        let light_vs = self.load_or_embed(dir_opt, "light_vs.json", EMBEDDED_LIGHT_VS_JSON)?;
        let dark_theme = self.load_or_embed(dir_opt, "dark_plus.json", EMBEDDED_DARK_PLUS_JSON)?;
        let light_theme = self.load_or_embed(dir_opt, "light_plus.json", EMBEDDED_LIGHT_PLUS_JSON)?;
        let dark_modern =
            self.load_or_embed(dir_opt, "dark_modern.json", EMBEDDED_DARK_MODERN_JSON)?;
        let light_modern =
            self.load_or_embed(dir_opt, "light_modern.json", EMBEDDED_LIGHT_MODERN_JSON)?;
        let dark_2026 = self.load_or_embed(dir_opt, "dark_2026.json", EMBEDDED_DARK_2026_JSON)?;
        let light_2026 = self.load_or_embed(dir_opt, "light_2026.json", EMBEDDED_LIGHT_2026_JSON)?;
        let monokai = self.load_or_embed(dir_opt, "monokai.json", EMBEDDED_MONOKAI_JSON)?;
        let monokai_dimmed = self.load_or_embed(
            dir_opt,
            "monokai_dimmed.json",
            EMBEDDED_MONOKAI_DIMMED_JSON,
        )?;
        let solarized_dark = self.load_or_embed(
            dir_opt,
            "solarized_dark.json",
            EMBEDDED_SOLARIZED_DARK_JSON,
        )?;
        let solarized_light = self.load_or_embed(
            dir_opt,
            "solarized_light.json",
            EMBEDDED_SOLARIZED_LIGHT_JSON,
        )?;
        let abyss = self.load_or_embed(dir_opt, "abyss.json", EMBEDDED_ABYSS_JSON)?;
        let kimbie_dark =
            self.load_or_embed(dir_opt, "kimbie_dark.json", EMBEDDED_KIMBIE_DARK_JSON)?;
        let quietlight =
            self.load_or_embed(dir_opt, "quietlight.json", EMBEDDED_QUIETLIGHT_JSON)?;
        let red = self.load_or_embed(dir_opt, "red.json", EMBEDDED_RED_JSON)?;
        let tomorrow_night_blue = self.load_or_embed(
            dir_opt,
            "tomorrow_night_blue.json",
            EMBEDDED_TOMORROW_NIGHT_BLUE_JSON,
        )?;
        let hc_black_theme = self.load_or_embed(hc_dir_opt, "hc_black.json", EMBEDDED_HC_BLACK_JSON)?;
        let hc_light_theme = self.load_or_embed(hc_dir_opt, "hc_light.json", EMBEDDED_HC_LIGHT_JSON)?;

        for alias in ["Visual Studio Dark", "Dark (Visual Studio)", "dark_vs"] {
            self.register_alias(alias, &dark_vs.name);
        }
        for alias in ["Visual Studio Light", "Light (Visual Studio)", "light_vs"] {
            self.register_alias(alias, &light_vs.name);
        }
        for alias in ["Default Dark+", "Dark+", "dark_plus"] {
            self.register_alias(alias, &dark_theme.name);
        }
        for alias in ["Default Light+", "Light+", "light_plus"] {
            self.register_alias(alias, &light_theme.name);
        }
        for alias in ["Default Dark Modern", "Dark Modern", "dark_modern"] {
            self.register_alias(alias, &dark_modern.name);
        }
        for alias in ["Default Light Modern", "Light Modern", "light_modern"] {
            self.register_alias(alias, &light_modern.name);
        }
        // Early names of the 2026 themes, which VS Code still accepts in settings.
        for alias in ["Dark 2026", "VS Code Dark", "Experimental Dark", "dark_2026"] {
            self.register_alias(alias, &dark_2026.name);
        }
        for alias in ["Light 2026", "VS Code Light", "Experimental Light", "light_2026"] {
            self.register_alias(alias, &light_2026.name);
        }
        for alias in ["Monokai", "monokai"] {
            self.register_alias(alias, &monokai.name);
        }
        for alias in ["Monokai Dimmed", "monokai_dimmed", "monokai-dimmed"] {
            self.register_alias(alias, &monokai_dimmed.name);
        }
        for alias in ["Solarized Dark", "solarized_dark", "solarized-dark"] {
            self.register_alias(alias, &solarized_dark.name);
        }
        for alias in ["Solarized Light", "solarized_light", "solarized-light"] {
            self.register_alias(alias, &solarized_light.name);
        }
        for alias in ["Abyss", "abyss"] {
            self.register_alias(alias, &abyss.name);
        }
        for alias in ["Kimbie Dark", "kimbie_dark", "kimbie-dark"] {
            self.register_alias(alias, &kimbie_dark.name);
        }
        for alias in ["Quiet Light", "quietlight", "quiet_light", "quiet-light"] {
            self.register_alias(alias, &quietlight.name);
        }
        for alias in ["Red", "red"] {
            self.register_alias(alias, &red.name);
        }
        for alias in [
            "Tomorrow Night Blue",
            "tomorrow_night_blue",
            "tomorrow-night-blue",
        ] {
            self.register_alias(alias, &tomorrow_night_blue.name);
        }
        for alias in [
            "Default High Contrast",
            "Default High Contrast Dark",
            "High Contrast",
            "hc_black",
        ] {
            self.register_alias(alias, &hc_black_theme.name);
        }
        for alias in [
            "Default High Contrast Light",
            "High Contrast Light",
            "hc_light",
        ] {
            self.register_alias(alias, &hc_light_theme.name);
        }

        // Refresh active theme if it corresponds to one of the built-in themes
        if let Some(refreshed) = self.get_theme(&self.current_theme.name).cloned() {
            self.current_theme = refreshed;
        }

        Ok(())
    }

    /// Parse a VS Code theme JSON/JSONC string, resolving any built-in relative `include`
    /// references (such as `"./dark_vs.json"` or `"./light_vs.json"`).
    pub fn parse_theme_json(json_str: &str) -> Result<ColorTheme, String> {
        Self::parse_theme_json_with_resolver(json_str, |include_rel| {
            lookup_embedded_theme_by_include(include_rel)
                .map(ToOwned::to_owned)
                .ok_or_else(|| format!("Theme include not found: {include_rel}"))
        })
    }

    /// Parse a VS Code theme JSON/JSONC string using a custom cycle-safe `include` resolver.
    pub fn parse_theme_json_with_resolver<F>(
        json_str: &str,
        mut resolver: F,
    ) -> Result<ColorTheme, String>
    where
        F: FnMut(&str) -> Result<String, String>,
    {
        let mut visited = HashSet::new();
        Self::parse_theme_json_recursive(json_str, &mut visited, 0, &mut resolver)
    }

    fn parse_theme_json_recursive<F>(
        json_str: &str,
        visited: &mut HashSet<String>,
        depth: usize,
        resolver: &mut F,
    ) -> Result<ColorTheme, String>
    where
        F: FnMut(&str) -> Result<String, String>,
    {
        const MAX_INCLUDE_DEPTH: usize = 16;
        let stripped = crate::configuration::strip_json_comments(json_str);
        let raw: RawThemeJson = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;

        let parent = if let Some(include_rel) = raw.include.as_deref() {
            let norm_key = include_rel.trim().replace('\\', "/").to_ascii_lowercase();
            if depth < MAX_INCLUDE_DEPTH
                && Self::is_safe_relative_include(include_rel)
                && !visited.contains(&norm_key)
            {
                visited.insert(norm_key);
                match resolver(include_rel) {
                    Ok(parent_json) => Some(Self::parse_theme_json_recursive(
                        &parent_json,
                        visited,
                        depth + 1,
                        resolver,
                    )?),
                    Err(_) => None,
                }
            } else {
                None
            }
        } else {
            None
        };

        Ok(Self::merge_raw_onto_parent(parent, raw))
    }

    pub fn default_dark_theme() -> ColorTheme {
        let mut colors = HashMap::new();
        colors.insert("editor.background".to_string(), "#1e1e1e".to_string());
        colors.insert("editor.foreground".to_string(), "#d4d4d4".to_string());
        colors.insert("activityBar.background".to_string(), "#333333".to_string());
        colors.insert("sideBar.background".to_string(), "#252526".to_string());
        colors.insert("statusBar.background".to_string(), "#007acc".to_string());

        ColorTheme {
            name: "Default Dark+".to_string(),
            kind: ThemeKind::Dark,
            colors,
            token_colors: vec![
                TokenColorRule {
                    name: Some("Comment".to_string()),
                    scope: vec!["comment".to_string()],
                    foreground: Some("#6A9955".to_string()),
                    background: None,
                    font_style: None,
                },
                TokenColorRule {
                    name: Some("Keyword".to_string()),
                    scope: vec!["keyword".to_string(), "storage".to_string()],
                    foreground: Some("#C586C0".to_string()),
                    background: None,
                    font_style: None,
                },
                TokenColorRule {
                    name: Some("String".to_string()),
                    scope: vec!["string".to_string()],
                    foreground: Some("#CE9178".to_string()),
                    background: None,
                    font_style: None,
                },
            ],
            semantic_highlighting: Some(true),
            semantic_token_colors: HashMap::new(),
        }
    }

    pub fn default_light_theme() -> ColorTheme {
        Self::parse_theme_json(EMBEDDED_LIGHT_PLUS_JSON).unwrap_or_else(|_| {
            let mut colors = HashMap::new();
            colors.insert("editor.background".to_string(), "#ffffff".to_string());
            colors.insert("editor.foreground".to_string(), "#000000".to_string());
            ColorTheme {
                name: "Light+ (default light)".to_string(),
                kind: ThemeKind::Light,
                colors,
                token_colors: Vec::new(),
                semantic_highlighting: Some(true),
                semantic_token_colors: HashMap::new(),
            }
        })
    }
}

fn normalize_theme_key(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::ConfigurationTarget;
    use serde_json::json;

    #[test]
    fn test_theme_parsing() {
        let json = r##"{
            "name": "Monokai Classic",
            "type": "dark",
            "colors": {
                "editor.background": "#272822",
                "editor.foreground": "#f8f8f2"
            },
            "tokenColors": [
                {
                    "name": "Function declaration",
                    "scope": "entity.name.function, support.function",
                    "settings": {
                        "foreground": "#a6e22e"
                    }
                }
            ]
        }"##;

        let theme = ThemeService::parse_theme_json(json).unwrap();
        assert_eq!(theme.name, "Monokai Classic");
        assert_eq!(theme.kind, ThemeKind::Dark);
        assert_eq!(theme.colors.get("editor.background"), Some(&"#272822".to_string()));
        assert_eq!(theme.token_colors.len(), 1);
        assert_eq!(theme.token_colors[0].scope, vec!["entity.name.function", "support.function"]);
    }

    #[test]
    fn test_builtin_themes_disk_load_and_switch_by_configuration() {
        let mut themes = ThemeService::new();
        let names = themes.registered_theme_names();
        assert!(names.iter().any(|n| n.contains("Dark+")));
        assert!(names.iter().any(|n| n.contains("Light+")));
        // Starts on VS Code's default theme, Dark 2026.
        assert_eq!(themes.current().kind, ThemeKind::Dark);
        assert_eq!(themes.current().name, DEFAULT_DARK_COLOR_THEME);
        assert_eq!(
            themes.current().colors.get("editor.background").map(String::as_str),
            Some("#121314")
        );

        // Switch via configuration `workbench.colorTheme`
        let cfg = ConfigurationService::new();
        cfg.update(
            "workbench.colorTheme",
            json!("Default Light+"),
            ConfigurationTarget::User,
        )
        .unwrap();
        assert!(themes.sync_with_configuration(&cfg).unwrap());
        assert_eq!(themes.current().kind, ThemeKind::Light);
        assert_eq!(
            themes.current().colors.get("editor.background").map(String::as_str),
            Some("#ffffff")
        );
        assert!(themes
            .current()
            .token_colors
            .iter()
            .any(|rule| rule.foreground.as_deref() == Some("#0000ff")));

        // Load a custom theme from disk and switch to it
        let dir = std::env::temp_dir().join(format!("rustcode_theme_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let custom_path = dir.join("nord_test.json");
        std::fs::write(
            &custom_path,
            r##"{
                // JSONC comment in theme file
                "name": "Nord Test",
                "type": "dark",
                "colors": {
                    "editor.background": "#2e3440",
                    "editor.foreground": "#d8dee9",
                },
                "tokenColors": [
                    {
                        "name": "Keyword",
                        "scope": ["keyword"],
                        "settings": { "foreground": "#81a1c1" },
                    },
                ],
            }"##,
        )
        .unwrap();

        let loaded = themes.load_theme_from_disk(&custom_path).unwrap();
        assert_eq!(loaded.name, "Nord Test");
        cfg.update(
            "workbench.colorTheme",
            json!("Nord Test"),
            ConfigurationTarget::Workspace,
        )
        .unwrap();
        assert!(themes.sync_with_configuration(&cfg).unwrap());
        assert_eq!(themes.current().name, "Nord Test");
        assert_eq!(
            themes.current().colors.get("editor.background").map(String::as_str),
            Some("#2e3440")
        );

        // Missing or unknown theme returns structured Err
        assert!(themes.set_theme_by_name("Missing Theme").is_err());
        assert!(themes.load_theme_from_disk(&dir.join("missing.json")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_icon_themes_and_product_icon_themes() {
        let mut themes = ThemeService::new();
        assert_eq!(
            themes.resolve_file_icon("main.rs", None).map(|(id, _)| id),
            Some("_rust".to_string())
        );

        let dir =
            std::env::temp_dir().join(format!("rustcode_icontheme_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let icon_json = dir.join("material-icons.json");
        std::fs::write(
            &icon_json,
            r##"{
                // Custom Material Icon Theme
                "iconDefinitions": {
                    "_file": { "iconPath": "./icons/file.svg" },
                    "_folder": { "iconPath": "./icons/folder.svg" },
                    "_folder_open": { "iconPath": "./icons/folder-open.svg" },
                    "_dts": { "iconPath": "./icons/dts.svg" },
                    "_ts": { "iconPath": "./icons/ts.svg" },
                    "_cargo": { "fontCharacter": "\\e901", "fontColor": "#dea584" },
                    "_src_folder": { "iconPath": "./icons/src.svg" },
                    "_src_folder_open": { "iconPath": "./icons/src-open.svg" }
                },
                "file": "_file",
                "folder": "_folder",
                "folderExpanded": "_folder_open",
                "fileNames": {
                    "cargo.toml": "_cargo"
                },
                "fileExtensions": {
                    "d.ts": "_dts",
                    "ts": "_ts"
                },
                "folderNames": {
                    "src": "_src_folder"
                },
                "folderNamesExpanded": {
                    "src": "_src_folder_open"
                }
            }"##,
        )
        .unwrap();
        themes
            .load_icon_theme_from_disk("material-icon-theme", "Material Icon Theme", &icon_json)
            .unwrap();
        themes.set_icon_theme("material-icon-theme").unwrap();

        assert_eq!(
            themes.resolve_file_icon("types.d.ts", None).map(|(id, _)| id),
            Some("_dts".to_string())
        );
        assert_eq!(
            themes.resolve_file_icon("index.ts", None).map(|(id, _)| id),
            Some("_ts".to_string())
        );
        let (cargo_id, cargo_def) = themes.resolve_file_icon("Cargo.toml", None).unwrap();
        assert_eq!(cargo_id, "_cargo");
        assert_eq!(cargo_def.unwrap().font_color.as_deref(), Some("#dea584"));
        assert_eq!(
            themes.resolve_folder_icon("src", false).map(|(id, _)| id),
            Some("_src_folder".to_string())
        );
        assert_eq!(
            themes.resolve_folder_icon("src", true).map(|(id, _)| id),
            Some("_src_folder_open".to_string())
        );

        let prod_json = dir.join("codicons-custom.json");
        std::fs::write(
            &prod_json,
            r#"{
                "iconDefinitions": {
                    "custom-run": { "fontCharacter": "\\eb01" }
                }
            }"#,
        )
        .unwrap();
        themes
            .load_product_icon_theme_from_disk("custom-codicons", "Custom Codicons", &prod_json)
            .unwrap();
        themes.set_product_icon_theme("custom-codicons").unwrap();
        assert_eq!(
            themes
                .resolve_product_icon("custom-run")
                .and_then(|d| d.font_character.as_deref()),
            Some("\\eb01")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_high_contrast_themes_kind_auto_detect_and_toggle() {
        let mut themes = ThemeService::new();
        let hc_dark = themes.get_theme("Default High Contrast").unwrap().clone();
        assert_eq!(hc_dark.kind, ThemeKind::HighContrast);
        assert!(hc_dark.kind.is_high_contrast());
        assert!(!hc_dark.kind.is_light());
        assert_eq!(hc_dark.colors.get("contrastBorder").map(String::as_str), Some("#6fc3df"));
        assert_eq!(
            hc_dark.colors.get("contrastActiveBorder").map(String::as_str),
            Some("#f38518")
        );

        let hc_light = themes.get_theme("Default High Contrast Light").unwrap().clone();
        assert_eq!(hc_light.kind, ThemeKind::HighContrastLight);
        assert!(hc_light.kind.is_high_contrast());
        assert!(hc_light.kind.is_light());
        assert_eq!(hc_light.colors.get("contrastBorder").map(String::as_str), Some("#0f4a85"));

        // autoDetectHighContrast with os_high_contrast=true switches to preferred HC theme
        let cfg = ConfigurationService::new();
        themes.sync_with_configuration_and_os(&cfg, true).unwrap();
        assert_eq!(themes.current().name, "Default High Contrast");
        assert_eq!(themes.current().kind, ThemeKind::HighContrast);

        // Toggle back restores previous non-HC Dark theme
        let restored = themes.toggle_high_contrast(&cfg).unwrap();
        assert!(restored.contains("Dark"));
        assert_eq!(themes.current().kind, ThemeKind::Dark);

        // Switching to Light+ then toggling HC picks High Contrast Light
        cfg.update(
            "workbench.colorTheme",
            json!("Default Light+"),
            ConfigurationTarget::User,
        )
        .unwrap();
        themes.sync_with_configuration_and_os(&cfg, false).unwrap();
        assert_eq!(themes.current().kind, ThemeKind::Light);

        let hc_light_name = themes.toggle_high_contrast(&cfg).unwrap();
        assert_eq!(hc_light_name, "Default High Contrast Light");
        assert_eq!(themes.current().kind, ThemeKind::HighContrastLight);

        // Toggle back returns to Light+
        let back = themes.toggle_high_contrast(&cfg).unwrap();
        assert_eq!(themes.current().kind, ThemeKind::Light);
        assert!(back.contains("Light"));
    }

    #[test]
    fn test_auto_detect_color_scheme_switches_dark_and_light() {
        let cfg = ConfigurationService::new();
        let mut themes = ThemeService::new();

        // Disabled by default: OS light preference does not override the configured theme.
        themes
            .sync_with_configuration_and_os_appearance(&cfg, false, Some(false))
            .unwrap();
        assert_eq!(themes.current().name, "Dark 2026");

        // Enable autoDetectColorScheme: OS light -> preferredLightColorTheme.
        cfg.update(
            "window.autoDetectColorScheme",
            json!(true),
            ConfigurationTarget::User,
        )
        .unwrap();
        themes
            .sync_with_configuration_and_os_appearance(&cfg, false, Some(false))
            .unwrap();
        assert_eq!(themes.current().name, "Light 2026");
        assert_eq!(themes.current().kind, ThemeKind::Light);

        // OS dark -> preferredDarkColorTheme.
        themes
            .sync_with_configuration_and_os_appearance(&cfg, false, Some(true))
            .unwrap();
        assert_eq!(themes.current().name, "Dark 2026");
        assert_eq!(themes.current().kind, ThemeKind::Dark);
    }

    #[test]
    fn test_color_customizations_apply_global_then_theme_block() {
        let themes = ThemeService::new();
        let theme = themes.get_theme("Default Dark Modern").unwrap();
        let custom = theme.with_customizations(&json!({
            "editor.background": "#000001",
            "statusBar.background": "#000002",
            "[Default Dark Modern]": { "statusBar.background": "#000003" },
            "[Other]": { "editor.background": "#000004" }
        }));
        assert_eq!(custom.colors["editor.background"], "#000001");
        assert_eq!(custom.colors["statusBar.background"], "#000003");
    }

    #[test]
    fn test_builtin_seti_resolves_languages_and_decodes_glyphs() {
        let seti = IconTheme::builtin_seti();
        let (id, def) = seti.resolve_file("main.rs", None).unwrap();
        assert_eq!(id, "_rust");
        assert!(def.and_then(IconDefinition::glyph).is_some());
        assert_eq!(seti.resolve_file("a.unknownext", None).unwrap().0, "_default");
    }

    #[test]
    fn test_theme_include_inheritance_chains_and_cycle_safety() {
        let dir = std::env::temp_dir().join(format!("rustcode_theme_inc_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();

        // Grandparent -> Parent -> Child chain with color/token/semantic overrides
        std::fs::write(
            dir.join("base.json"),
            r##"{
                "name": "Base",
                "type": "dark",
                "semanticHighlighting": false,
                "colors": {
                    "editor.background": "#101010",
                    "editor.foreground": "#eeeeee",
                    "statusBar.background": "#111111"
                },
                "tokenColors": [
                    { "scope": "comment", "settings": { "foreground": "#555555", "background": "#222222" } }
                ],
                "semanticTokenColors": {
                    "variable": "#aaaaaa",
                    "function": { "foreground": "#bbbbbb", "bold": true }
                }
            }"##,
        )
        .unwrap();

        std::fs::write(
            dir.join("mid.json"),
            r##"{
                "include": "./base.json",
                "semanticHighlighting": true,
                "colors": {
                    "statusBar.background": "#222222",
                    "sideBar.background": "#181818"
                },
                "tokenColors": [
                    { "scope": "keyword", "settings": { "foreground": "#ff00ff" } }
                ],
                "semanticTokenColors": {
                    "function": "#cccccc"
                }
            }"##,
        )
        .unwrap();

        std::fs::write(
            dir.join("sub").join("child.json"),
            r##"{
                "name": "Child Theme",
                "include": "../mid.json",
                "colors": {
                    "editor.background": "#050505"
                },
                "tokenColors": [
                    { "scope": "string", "settings": { "foreground": "#00ff00", "fontStyle": "italic" } }
                ],
                "semanticTokenColors": {
                    "parameter": { "foreground": "#ff8800", "italic": true, "underline": true }
                }
            }"##,
        )
        .unwrap();

        let mut svc = ThemeService::new();
        let child = svc.load_theme_from_disk(&dir.join("sub").join("child.json")).unwrap();
        assert_eq!(child.name, "Child Theme");
        assert_eq!(child.kind, ThemeKind::Dark);
        assert_eq!(child.semantic_highlighting, Some(true));
        // Child overrides grandparent; parent overrides grandparent; grandparent inherited
        assert_eq!(child.colors["editor.background"], "#050505");
        assert_eq!(child.colors["statusBar.background"], "#222222");
        assert_eq!(child.colors["sideBar.background"], "#181818");
        assert_eq!(child.colors["editor.foreground"], "#eeeeee");
        // Token rules ordered grandparent -> parent -> child, preserving token `background`
        assert_eq!(child.token_colors.len(), 3);
        assert_eq!(child.token_colors[0].background.as_deref(), Some("#222222"));
        assert_eq!(child.token_colors[1].foreground.as_deref(), Some("#ff00ff"));
        assert_eq!(child.token_colors[2].font_style.as_deref(), Some("italic"));
        // Semantic token colors merged with child overriding parent
        assert_eq!(child.semantic_token_colors["variable"].foreground.as_deref(), Some("#aaaaaa"));
        assert_eq!(child.semantic_token_colors["function"].foreground.as_deref(), Some("#cccccc"));
        assert_eq!(child.semantic_token_colors["parameter"].italic, Some(true));
        assert_eq!(child.semantic_token_colors["parameter"].underline, Some(true));

        // Cycle safety: A -> B -> A must terminate cleanly without stack overflow or panic
        std::fs::write(
            dir.join("cycle_a.json"),
            r##"{ "name": "Cycle A", "include": "./cycle_b.json", "colors": { "editor.background": "#111111" } }"##,
        )
        .unwrap();
        std::fs::write(
            dir.join("cycle_b.json"),
            r##"{ "name": "Cycle B", "include": "./cycle_a.json", "colors": { "editor.foreground": "#222222" } }"##,
        )
        .unwrap();
        let cyclic = svc.load_theme_from_disk(&dir.join("cycle_a.json")).unwrap();
        assert_eq!(cyclic.name, "Cycle A");
        assert_eq!(cyclic.colors["editor.background"], "#111111");
        assert_eq!(cyclic.colors["editor.foreground"], "#222222");

        // Null color entry in child unsets inherited parent color without failing parse
        let unset_path = dir.join("unset.json");
        std::fs::write(
            &unset_path,
            r##"{
                "name": "Unset Test",
                "include": "./base.json",
                "colors": {
                    "sideBar.background": null,
                    "editor.background": "#123456"
                }
            }"##,
        )
        .unwrap();
        let unset_theme = svc.load_theme_from_disk(&unset_path).unwrap();
        assert_eq!(unset_theme.colors["editor.background"], "#123456");
        assert!(!unset_theme.colors.contains_key("sideBar.background"));

        // Absolute / rooted `include` paths must be rejected and must not read arbitrary files
        let abs_target = dir.join("abs_secret.json");
        std::fs::write(
            &abs_target,
            r##"{
                "name": "Secret",
                "colors": { "editor.foreground": "#ff00ff" }
            }"##,
        )
        .unwrap();
        let abs_inc = dir.join("abs_include.json");
        let abs_json = serde_json::json!({
            "name": "Abs Guard Test",
            "include": abs_target.to_string_lossy().to_string(),
            "colors": { "editor.background": "#050505" }
        });
        std::fs::write(&abs_inc, serde_json::to_string(&abs_json).unwrap()).unwrap();
        let abs_loaded = svc.load_theme_from_disk(&abs_inc).unwrap();
        assert_eq!(abs_loaded.colors["editor.background"], "#050505");
        assert!(
            !abs_loaded.colors.contains_key("editor.foreground"),
            "absolute include path must be ignored"
        );
        assert!(!ThemeService::is_safe_relative_include("/etc/passwd"));
        assert!(!ThemeService::is_safe_relative_include("\\Windows\\win.ini"));
        assert!(!ThemeService::is_safe_relative_include("C:\\themes\\dark.json"));
        assert!(ThemeService::is_safe_relative_include("./dark_vs.json"));
        assert!(ThemeService::is_safe_relative_include("../themes/dark_vs.json"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_all_builtin_vscode_themes_registered_with_include_inheritance() {
        let svc = ThemeService::new();
        let expected = [
            ("Visual Studio Dark", ThemeKind::Dark, "#1e1e1e"),
            ("Visual Studio Light", ThemeKind::Light, "#ffffff"),
            ("Default Dark+", ThemeKind::Dark, "#1e1e1e"),
            ("Default Light+", ThemeKind::Light, "#ffffff"),
            ("Dark 2026", ThemeKind::Dark, "#121314"),
            ("Light 2026", ThemeKind::Light, "#FFFFFF"),
            ("Default Dark Modern", ThemeKind::Dark, "#1F1F1F"),
            ("Default Light Modern", ThemeKind::Light, "#FFFFFF"),
            ("Monokai", ThemeKind::Dark, "#272822"),
            ("Monokai Dimmed", ThemeKind::Dark, "#1e1e1e"),
            ("Solarized Dark", ThemeKind::Dark, "#002b36"),
            ("Solarized Light", ThemeKind::Light, "#fdf6e3"),
            ("Abyss", ThemeKind::Dark, "#000c18"),
            ("Kimbie Dark", ThemeKind::Dark, "#221a0f"),
            ("Quiet Light", ThemeKind::Light, "#f5f5f5"),
            ("Red", ThemeKind::Dark, "#390000"),
            ("Tomorrow Night Blue", ThemeKind::Dark, "#002451"),
            ("Default High Contrast", ThemeKind::HighContrast, "#000000"),
            ("Default High Contrast Light", ThemeKind::HighContrastLight, "#ffffff"),
        ];
        for (name, kind, expected_bg) in expected {
            let theme = svc
                .get_theme(name)
                .unwrap_or_else(|| panic!("missing built-in theme '{name}'"));
            assert_eq!(theme.kind, kind, "wrong ThemeKind for '{name}'");
            assert_eq!(
                theme.colors.get("editor.background").map(String::as_str),
                Some(expected_bg),
                "unexpected editor.background for '{name}'"
            );
            let min_rules = if kind.is_high_contrast() { 5 } else { 10 };
            assert!(
                theme.token_colors.len() >= min_rules,
                "expected at least {min_rules} tokenColors for '{name}', got {}",
                theme.token_colors.len()
            );
        }

        // Verify Dark+ inherited base rules from dark_vs.json AND added Dark+ rules
        let dark_plus = svc.get_theme("Default Dark+").unwrap();
        assert!(dark_plus.token_colors.len() > 40);
        assert!(dark_plus.is_semantic_highlighting_enabled());
        assert_eq!(
            dark_plus.colors.get("terminal.ansiRed").map(String::as_str),
            Some("#cd3131")
        );
        assert_eq!(
            dark_plus
                .semantic_token_colors
                .get("newOperator")
                .and_then(|r| r.foreground.as_deref()),
            Some("#C586C0")
        );

        // Verify Light+ inherited base rules from light_vs.json AND added Light+ rules
        let light_plus = svc.get_theme("Default Light+").unwrap();
        assert!(light_plus.token_colors.len() > 40);
        assert!(light_plus.is_semantic_highlighting_enabled());
        assert_eq!(
            light_plus
                .semantic_token_colors
                .get("newOperator")
                .and_then(|r| r.foreground.as_deref()),
            Some("#AF00DB")
        );
    }

    #[test]
    fn dark_2026_overrides_the_token_colors_it_inherits_from_dark_modern() {
        let svc = ThemeService::new();
        let theme = svc.get_theme("Dark 2026").unwrap();
        let fg = |scopes: &[&str]| theme.match_token_scopes(scopes).foreground;
        assert_eq!(fg(&["source.python", "string.quoted.double"]).as_deref(), Some("#A5D6FF"));
        assert_eq!(fg(&["source.python", "entity.name.function"]).as_deref(), Some("#D2A8FF"));
        assert_eq!(fg(&["source.python", "comment.line"]).as_deref(), Some("#8B949E"));
    }

    #[test]
    fn test_multi_theme_wildcard_token_and_semantic_customizations() {
        let svc = ThemeService::new();
        let dark_modern = svc.get_theme("Default Dark Modern").unwrap();
        let solarized_light = svc.get_theme("Solarized Light").unwrap();

        // Multi-theme `[A][B]` and wildcard `[*Dark*]` blocks; exact overrides wildcard
        let color_cust = json!({
            "editor.background": "#101010",
            "[*Dark*]": {
                "editor.background": "#202020",
                "statusBar.background": "#222222"
            },
            "[Monokai][Default Dark Modern]": {
                "statusBar.background": "#333333"
            },
            "[*Light*]": {
                "editor.background": "#fefefe"
            }
        });
        let dm_custom = dark_modern.with_customizations(&color_cust);
        assert_eq!(dm_custom.colors["editor.background"], "#202020");
        assert_eq!(dm_custom.colors["statusBar.background"], "#333333");

        let sl_custom = solarized_light.with_customizations(&color_cust);
        assert_eq!(sl_custom.colors["editor.background"], "#fefefe");

        // `[*Dark*]` also matches dark themes whose name does not contain "Dark" (e.g. Monokai)
        let monokai = svc.get_theme("Monokai").unwrap();
        let monokai_custom = monokai.with_customizations(&color_cust);
        assert_eq!(monokai_custom.colors["editor.background"], "#202020");
        assert_eq!(monokai_custom.colors["statusBar.background"], "#333333");

        // `editor.tokenColorCustomizations` shorthands + textMateRules + wildcard/multi-theme
        let token_cust = json!({
            "comments": "#888888",
            "[*Dark*]": {
                "strings": { "foreground": "#99ff99", "fontStyle": "italic" },
                "textMateRules": [
                    {
                        "scope": "entity.name.function",
                        "settings": { "foreground": "#ffcc00", "background": "#112233", "fontStyle": "bold" }
                    }
                ]
            },
            "[Solarized Light][Quiet Light]": {
                "keywords": "#aa00aa"
            }
        });
        let dm_tok = dark_modern.with_token_color_customizations(&token_cust);
        assert!(dm_tok
            .token_colors
            .iter()
            .any(|r| r.foreground.as_deref() == Some("#888888")));
        assert!(dm_tok
            .token_colors
            .iter()
            .any(|r| r.foreground.as_deref() == Some("#99ff99")
                && r.font_style.as_deref() == Some("italic")));
        assert!(dm_tok
            .token_colors
            .iter()
            .any(|r| r.background.as_deref() == Some("#112233")
                && r.font_style.as_deref() == Some("bold")));
        assert!(!dm_tok
            .token_colors
            .iter()
            .any(|r| r.foreground.as_deref() == Some("#aa00aa")));

        // `editor.semanticTokenColorCustomizations` enabled + rules + wildcard/multi-theme
        let sem_cust = json!({
            "enabled": false,
            "rules": {
                "variable.readonly": "#abcdef"
            },
            "[*Dark*]": {
                "enabled": true,
                "rules": {
                    "function.declaration:rust": { "foreground": "#11aaee", "bold": true, "strikethrough": true }
                }
            }
        });
        let dm_sem = dark_modern.with_semantic_token_color_customizations(&sem_cust);
        assert_eq!(dm_sem.semantic_highlighting, Some(true));
        assert_eq!(
            dm_sem.semantic_token_colors["variable.readonly"].foreground.as_deref(),
            Some("#abcdef")
        );
        let rust_fn = &dm_sem.semantic_token_colors["function.declaration:rust"];
        assert_eq!(rust_fn.foreground.as_deref(), Some("#11aaee"));
        assert_eq!(rust_fn.bold, Some(true));
        assert_eq!(rust_fn.strikethrough, Some(true));

        let sl_sem = solarized_light.with_semantic_token_color_customizations(&sem_cust);
        assert_eq!(sl_sem.semantic_highlighting, Some(false));
        assert!(!sl_sem
            .semantic_token_colors
            .contains_key("function.declaration:rust"));

        // Unicode/multi-byte theme names match safely without UTF-8 panics
        assert_eq!(
            match_theme_customization_key("[*ダーク*][テーマ🌙]", "カスタムダーク"),
            Some(false)
        );
        assert_eq!(
            match_theme_customization_key("[*ダーク*][テーマ🌙]", "テーマ🌙"),
            Some(true)
        );
    }

    #[test]
    fn test_linux_high_contrast_detection_parsers() {
        assert!(is_high_contrast_theme_name("HighContrast"));
        assert!(is_high_contrast_theme_name("'HighContrastInverse'"));
        assert!(is_high_contrast_theme_name("HighContrast:dark"));
        assert!(is_high_contrast_theme_name("Adwaita-High-Contrast"));
        assert!(!is_high_contrast_theme_name("Adwaita-dark"));
        assert!(!is_high_contrast_theme_name("Yaru"));

        assert!(parse_gtk_settings_ini_high_contrast(
            "[Settings]\ngtk-theme-name=HighContrastInverse\ngtk-application-prefer-dark-theme=1\n"
        ));
        assert!(!parse_gtk_settings_ini_high_contrast(
            "[Settings]\n# gtk-theme-name=HighContrast\ngtk-theme-name=Adwaita\n"
        ));

        assert!(parse_freedesktop_contrast_output("(<<uint32 1>>,)"));
        assert!(parse_freedesktop_contrast_output("(<uint32 1>,)"));
        assert!(parse_freedesktop_contrast_output("variant uint32 1"));
        assert!(!parse_freedesktop_contrast_output("(<<uint32 0>>,)"));
        assert!(!parse_freedesktop_contrast_output("(<<uint32 10>>,)"));
        assert!(!parse_freedesktop_contrast_output("serial=1 variant uint32 0"));
        assert!(!parse_freedesktop_contrast_output(""));
    }

    #[test]
    fn test_scope_matcher_wired_into_color_theme_and_theme_service() {
        let theme = ThemeService::parse_theme_json(
            r##"{
                "name": "Scope Matcher Integration",
                "type": "dark",
                "semanticHighlighting": true,
                "colors": {
                    "editor.foreground": "#D4D4D4",
                    "editor.background": "#1E1E1E"
                },
                "tokenColors": [
                    {
                        "scope": "string",
                        "settings": { "foreground": "#CE9178", "fontStyle": "italic" }
                    },
                    {
                        "scope": "string - string.interpolated",
                        "settings": { "foreground": "#11AA22", "background": "#002211" }
                    },
                    {
                        "scope": "source.rust meta.function entity.name.function",
                        "settings": { "foreground": "#DCDCAA", "fontStyle": "bold underline" }
                    },
                    {
                        "scope": "entity.name.function",
                        "settings": { "foreground": "#AAAAAA", "fontStyle": "" }
                    },
                    {
                        "scope": "comment",
                        "settings": { "foreground": "#6A9955" }
                    },
                    {
                        "scope": "comment.line",
                        "settings": { "foreground": "#555555", "fontStyle": "italic" }
                    },
                    {
                        "scope": "comment.line",
                        "settings": { "foreground": "#6A9955", "fontStyle": "strikethrough" }
                    }
                ],
                "semanticTokenColors": {
                    "function.deprecated:rust": { "foreground": "#FF5555", "strikethrough": true, "bold": false }
                }
            }"##,
        )
        .unwrap();

        // 1. Multi-scope descendant chain beats plain scope and applies bold + underline
        let fn_in_rust = theme.match_token_scopes(&[
            "source.rust",
            "meta.function.rust",
            "entity.name.function.rust",
        ]);
        assert_eq!(fn_in_rust.foreground.as_deref(), Some("#DCDCAA"));
        assert_eq!(
            fn_in_rust.font_style,
            Some(FontStyle {
                bold: true,
                italic: false,
                underline: true,
                strikethrough: false,
            })
        );

        // 2. Explicit `fontStyle: ""` resets to FontStyle::NONE
        let plain_fn = theme.match_token_scopes(&["source.js", "entity.name.function.js"]);
        assert_eq!(plain_fn.foreground.as_deref(), Some("#AAAAAA"));
        assert_eq!(plain_fn.font_style, Some(FontStyle::NONE));

        // 3. `-` exclusion rule applies background when not excluded, skipped when excluded
        let regular_str = theme.match_token_scopes(&["source.ts", "string.quoted.double"]);
        assert_eq!(regular_str.foreground.as_deref(), Some("#11AA22"));
        assert_eq!(regular_str.background.as_deref(), Some("#002211"));
        let interp_str =
            theme.match_token_scopes(&["source.ts", "string.quoted.double", "string.interpolated"]);
        assert_eq!(interp_str.foreground.as_deref(), Some("#CE9178"));
        assert_ne!(interp_str.background.as_deref(), Some("#002211"));

        // 4. Last-wins tie-breaking on equal specificity
        let comment = theme.match_token_scopes(&["source.rust", "comment.line.double-slash"]);
        assert_eq!(comment.foreground.as_deref(), Some("#6A9955"));
        assert_eq!(
            comment.font_style,
            Some(FontStyle {
                strikethrough: true,
                ..FontStyle::NONE
            })
        );

        // 5. Semantic token rule overlays TextMate style & resets bold=false while enabling strikethrough
        let sem_over = theme.match_semantic_token_over_textmate(
            "function",
            &["deprecated"],
            "rust",
            &["source.rust", "meta.function.rust", "entity.name.function.rust"],
        );
        assert_eq!(sem_over.foreground.as_deref(), Some("#FF5555"));
        let fs = sem_over.font_style.unwrap();
        assert!(!fs.bold);
        assert!(fs.underline); // inherited from TextMate base!
        assert!(fs.strikethrough);

        // 6. Semantic token fallback via TextMate `scopesToProbe` (no explicit rule for `comment`)
        let sem_comment = theme.match_semantic_token("comment", &[] as &[&str], "rust");
        assert_eq!(sem_comment.foreground.as_deref(), Some("#6A9955"));

        // 7. ThemeService convenience delegates match active theme
        let mut svc = ThemeService::new();
        svc.set_theme(theme);
        assert_eq!(
            svc.resolve_token_style(&["source.rust", "comment.line"]).foreground.as_deref(),
            Some("#6A9955")
        );
        assert_eq!(
            svc.resolve_semantic_token_style("function", &["deprecated"], "rust")
                .foreground
                .as_deref(),
            Some("#FF5555")
        );
    }

    #[test]
    fn test_icon_theme_overrides_root_folders_hides_arrows_and_vs_minimal() {
        let svc = ThemeService::new();
        assert!(svc.get_icon_theme("vs-minimal").is_some());
        assert!(svc.get_icon_theme("vs-seti").is_some());

        let minimal = IconTheme::builtin_minimal();
        assert!(minimal.has_folder_icons());
        assert_eq!(
            minimal.resolve_file_for_kind("a.txt", None, ThemeKind::Dark).unwrap().0,
            "_file_dark"
        );
        assert_eq!(
            minimal.resolve_file_for_kind("a.txt", None, ThemeKind::Light).unwrap().0,
            "_file_light"
        );
        assert_eq!(
            minimal
                .resolve_file_for_kind("a.txt", None, ThemeKind::HighContrast)
                .unwrap()
                .0,
            "_file_hc"
        );
        assert_eq!(
            minimal
                .resolve_folder_for_kind("workspace", true, true, ThemeKind::Dark)
                .unwrap()
                .0,
            "_root_folder_open_dark"
        );

        let material = ThemeService::parse_icon_theme_json(
            "material",
            "Material Icon Theme",
            Some(Path::new("/ext/material")),
            r##"{
                "hidesExplorerArrows": true,
                "fonts": [{ "id": "matfont", "src": [{ "path": "./mat.ttf", "format": "truetype" }] }],
                "iconDefinitions": {
                    "_file": { "iconPath": "./icons/file.svg" },
                    "_file_light": { "iconPath": "./icons/file-light.svg" },
                    "_file_hc": { "iconPath": "./icons/file-hc.svg" },
                    "_rust": { "iconPath": "./icons/rust.svg" },
                    "_folder": { "iconPath": "./icons/folder.svg" },
                    "_folder_open": { "iconPath": "./icons/folder-open.svg" },
                    "_root": { "iconPath": "./icons/root.svg" },
                    "_root_open": { "iconPath": "./icons/root-open.svg" },
                    "_src": { "iconPath": "./icons/folder-src.svg" },
                    "_src_open": { "iconPath": "./icons/folder-src-open.svg" }
                },
                "file": "_file",
                "folder": "_folder",
                "folderExpanded": "_folder_open",
                "rootFolder": "_root",
                "rootFolderExpanded": "_root_open",
                "fileExtensions": { "rs": "_rust" },
                "folderNames": { "src": "_src" },
                "folderNamesExpanded": { "src": "_src_open" },
                "light": { "file": "_file_light" },
                "highContrast": { "file": "_file_hc" }
            }"##,
        )
        .unwrap();

        assert!(material.hides_explorer_arrows);
        assert_eq!(material.font_definition(None).unwrap().id, "matfont");
        assert_eq!(
            material.resolve_folder_for_kind("my-app", false, true, ThemeKind::Dark).unwrap().0,
            "_root"
        );
        assert_eq!(
            material.resolve_folder_for_kind("my-app", true, true, ThemeKind::Dark).unwrap().0,
            "_root_open"
        );
        assert_eq!(
            material.resolve_folder_for_kind("src", true, false, ThemeKind::Dark).unwrap().0,
            "_src_open"
        );
        assert_eq!(
            material.resolve_file_for_kind("unknown.xyz", None, ThemeKind::Light).unwrap().0,
            "_file_light"
        );
        assert_eq!(
            material.resolve_file_for_kind("unknown.xyz", None, ThemeKind::HighContrast).unwrap().0,
            "_file_hc"
        );
        assert!(material.resolve_asset_path("/etc/passwd").is_none());
        assert!(material.resolve_asset_path("./icons/rust.svg").is_some());
    }
}
