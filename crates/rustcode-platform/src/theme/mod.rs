//! Theme service loading VS Code theme JSON files.

use crate::configuration::{ConfigurationService, ConfigurationTarget};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

const EMBEDDED_DARK_PLUS_JSON: &str =
    include_str!("../../../../resources/default-themes/dark_plus.json");
const EMBEDDED_LIGHT_PLUS_JSON: &str =
    include_str!("../../../../resources/default-themes/light_plus.json");
const EMBEDDED_DARK_MODERN_JSON: &str =
    include_str!("../../../../resources/default-themes/dark_modern.json");
const EMBEDDED_LIGHT_MODERN_JSON: &str =
    include_str!("../../../../resources/default-themes/light_modern.json");
const EMBEDDED_SETI_ICON_THEME_JSON: &str =
    include_str!("../../../../resources/icon-themes/vs-seti-icon-theme.json");
const EMBEDDED_HC_BLACK_JSON: &str =
    include_str!("../../../../resources/themes/hc_black.json");
const EMBEDDED_HC_LIGHT_JSON: &str =
    include_str!("../../../../resources/themes/hc_light.json");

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

/// Detect whether the host OS currently has High Contrast mode enabled.
///
/// On Windows, queries `SystemParametersInfoW(SPI_GETHIGHCONTRAST)` via `windows-sys`; on
/// macOS, reads the "Increase contrast" accessibility preference. Other platforms return `false`.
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
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenColorRule {
    pub name: Option<String>,
    pub scope: Vec<String>,
    pub foreground: Option<String>,
    pub font_style: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColorTheme {
    pub name: String,
    pub kind: ThemeKind,
    pub colors: HashMap<String, String>,
    pub token_colors: Vec<TokenColorRule>,
}

impl ColorTheme {
    /// Apply `workbench.colorCustomizations`: top-level `"token": "#hex"` entries, then
    /// `"[Theme Name]"` blocks naming this theme.
    pub fn with_customizations(&self, customizations: &serde_json::Value) -> ColorTheme {
        let mut theme = self.clone();
        let Some(map) = customizations.as_object() else {
            return theme;
        };
        for (key, value) in map {
            if let Some(color) = value.as_str() {
                theme.colors.insert(key.clone(), color.to_string());
            }
        }
        let own = normalize_theme_key(&self.name);
        for (key, value) in map {
            let Some(name) = key.strip_prefix('[').and_then(|k| k.strip_suffix(']')) else {
                continue;
            };
            if normalize_theme_key(name) != own {
                continue;
            }
            if let Some(block) = value.as_object() {
                for (token, color) in block {
                    if let Some(color) = color.as_str() {
                        theme.colors.insert(token.clone(), color.to_string());
                    }
                }
            }
        }
        theme
    }
}

#[derive(Debug, Deserialize)]
struct RawThemeJson {
    name: Option<String>,
    #[serde(rename = "type")]
    theme_type: Option<String>,
    colors: Option<HashMap<String, String>>,
    #[serde(rename = "tokenColors")]
    token_colors: Option<Vec<RawTokenColor>>,
}

#[derive(Debug, Deserialize)]
struct RawTokenColor {
    name: Option<String>,
    scope: Option<RawScope>,
    settings: RawTokenSettings,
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
    #[serde(rename = "fontStyle")]
    font_style: Option<String>,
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
}

impl IconDefinition {
    /// Decode `fontCharacter` (either a literal character or a `\\E023` escape).
    pub fn glyph(&self) -> Option<char> {
        let raw = self.font_character.as_deref()?;
        match raw.strip_prefix('\\') {
            Some(hex) => u32::from_str_radix(hex, 16).ok().and_then(char::from_u32),
            None => raw.chars().next(),
        }
    }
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

    /// Icon id and definition for a file: file name, then longest extension, then language id
    /// (derived from the extension when not given), then the theme default.
    pub fn resolve_file(
        &self,
        file_name: &str,
        language_id: Option<&str>,
    ) -> Option<(String, Option<&IconDefinition>)> {
        let base_name = Path::new(file_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(file_name);
        let lower = base_name.to_ascii_lowercase();
        let derived = lower
            .rsplit_once('.')
            .map(|(_, ext)| rustcode_base::map_ext_to_lang_id(ext));

        let icon_id = self
            .file_names
            .get(base_name)
            .or_else(|| self.file_names.get(&lower))
            .or_else(|| {
                // Match longest multi-part extension first (e.g. `d.ts` before `ts`).
                let mut rest = lower.as_str();
                while let Some((_, tail)) = rest.split_once('.') {
                    if let Some(id) = self.file_extensions.get(tail) {
                        return Some(id);
                    }
                    rest = tail;
                }
                None
            })
            .or_else(|| {
                language_id
                    .or(derived.as_deref())
                    .and_then(|lang| self.language_ids.get(lang))
            })
            .or(self.file.as_ref())?
            .clone();

        let def = self.icon_definitions.get(&icon_id);
        Some((icon_id, def))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductIconDefinition {
    #[serde(default)]
    pub font_character: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductIconTheme {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub icon_definitions: HashMap<String, ProductIconDefinition>,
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
        svc.register_builtin_icon_themes();
        svc
    }

    fn register_builtin_icon_themes(&mut self) {
        self.register_icon_theme(IconTheme::builtin_seti());

        let mut default_product = ProductIconTheme {
            id: "Default".to_string(),
            label: "Default".to_string(),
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
                },
            );
        }
        self.register_product_icon_theme(default_product);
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
        if let Some(icon_theme) = config.get::<String>("workbench.iconTheme") {
            let norm = normalize_theme_key(&icon_theme);
            if self.icon_themes.contains_key(&norm) {
                self.active_icon_theme_id = Some(norm);
            }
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
                        "Default Light Modern".to_string()
                    } else {
                        "Default Dark Modern".to_string()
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

    pub fn registered_icon_theme_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.icon_themes.values().map(|t| t.id.clone()).collect();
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
        self.active_icon_theme()?.resolve_file(file_name, language_id)
    }

    pub fn resolve_folder_icon(
        &self,
        folder_name: &str,
        expanded: bool,
    ) -> Option<(String, Option<&IconDefinition>)> {
        let theme = self.active_icon_theme()?;
        let base_name = Path::new(folder_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(folder_name);
        let lower = base_name.to_ascii_lowercase();

        let icon_id = if expanded {
            theme
                .folder_names_expanded
                .get(base_name)
                .or_else(|| theme.folder_names_expanded.get(&lower))
                .or_else(|| theme.folder_names.get(base_name))
                .or_else(|| theme.folder_names.get(&lower))
                .or(theme.folder_expanded.as_ref())
                .or(theme.folder.as_ref())?
                .clone()
        } else {
            theme
                .folder_names
                .get(base_name)
                .or_else(|| theme.folder_names.get(&lower))
                .or(theme.folder.as_ref())?
                .clone()
        };

        let def = theme.icon_definitions.get(&icon_id);
        Some((icon_id, def))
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
        let stripped = crate::configuration::strip_json_comments(json_str);
        let mut theme: ProductIconTheme =
            serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        theme.id = id.into();
        theme.label = label.into();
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
        let theme = Self::parse_product_icon_theme_json(id, label, &content)?;
        self.register_product_icon_theme(theme.clone());
        Ok(theme)
    }

    pub fn resolve_product_icon(&self, icon_id: &str) -> Option<&ProductIconDefinition> {
        self.active_product_icon_theme()?
            .icon_definitions
            .get(icon_id)
    }

    /// Load a VS Code theme JSON/JSONC file from disk, register it, and return it.
    pub fn load_theme_from_disk(&mut self, path: &Path) -> Result<ColorTheme, String> {
        let content = std::fs::read_to_string(path).map_err(|err| {
            format!("Failed to read theme file '{}': {}", path.display(), err)
        })?;
        let theme = Self::parse_theme_json(&content)?;
        self.register_theme(theme.clone());
        Ok(theme)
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

    /// Register built-in Dark+, Light+, High Contrast, and High Contrast Light themes
    /// from `themes_dir` (if provided and files exist), falling back to `resources/default-themes`,
    /// `resources/themes`, or embedded theme definitions.
    pub fn register_builtin_themes(&mut self, themes_dir: Option<&Path>) -> Result<(), String> {
        let fallback_dir = Path::new("resources").join("default-themes");
        let hc_fallback_dir = Path::new("resources").join("themes");
        let dir_opt = themes_dir.or_else(|| fallback_dir.is_dir().then_some(fallback_dir.as_path()));
        let hc_dir_opt =
            themes_dir.or_else(|| hc_fallback_dir.is_dir().then_some(hc_fallback_dir.as_path()));

        let dark_theme = self.load_or_embed(dir_opt, "dark_plus.json", EMBEDDED_DARK_PLUS_JSON)?;
        let light_theme = self.load_or_embed(dir_opt, "light_plus.json", EMBEDDED_LIGHT_PLUS_JSON)?;
        let hc_black_theme = self.load_or_embed(hc_dir_opt, "hc_black.json", EMBEDDED_HC_BLACK_JSON)?;
        let hc_light_theme = self.load_or_embed(hc_dir_opt, "hc_light.json", EMBEDDED_HC_LIGHT_JSON)?;

        for alias in ["Default Dark+", "Dark+", "dark_plus"] {
            self.register_alias(alias, &dark_theme.name);
        }
        for alias in ["Default Light+", "Light+", "light_plus"] {
            self.register_alias(alias, &light_theme.name);
        }
        let dark_modern =
            self.load_or_embed(dir_opt, "dark_modern.json", EMBEDDED_DARK_MODERN_JSON)?;
        let light_modern =
            self.load_or_embed(dir_opt, "light_modern.json", EMBEDDED_LIGHT_MODERN_JSON)?;
        for alias in ["Default Dark Modern", "Dark Modern", "dark_modern"] {
            self.register_alias(alias, &dark_modern.name);
        }
        for alias in ["Default Light Modern", "Light Modern", "light_modern"] {
            self.register_alias(alias, &light_modern.name);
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
        let active_key = normalize_theme_key(&self.current_theme.name);
        if active_key == normalize_theme_key("Default Dark+")
            || active_key == normalize_theme_key(&dark_theme.name)
        {
            self.current_theme = dark_theme;
        } else if active_key == normalize_theme_key("Default Light+")
            || active_key == normalize_theme_key(&light_theme.name)
        {
            self.current_theme = light_theme;
        } else if active_key == normalize_theme_key(&dark_modern.name) {
            self.current_theme = dark_modern;
        } else if active_key == normalize_theme_key(&light_modern.name) {
            self.current_theme = light_modern;
        } else if active_key == normalize_theme_key(&hc_black_theme.name) {
            self.current_theme = hc_black_theme;
        } else if active_key == normalize_theme_key(&hc_light_theme.name) {
            self.current_theme = hc_light_theme;
        }

        Ok(())
    }

    /// Parse a VS Code theme JSON string (supports JSONC).
    pub fn parse_theme_json(json_str: &str) -> Result<ColorTheme, String> {
        let stripped = crate::configuration::strip_json_comments(json_str);
        let raw: RawThemeJson = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;

        let name = raw.name.unwrap_or_else(|| "Custom Theme".to_string());
        let kind = match raw.theme_type.as_deref() {
            Some("light") => ThemeKind::Light,
            Some("hcLight") | Some("hc-light") => ThemeKind::HighContrastLight,
            Some("hc") | Some("hcDark") | Some("hc-black") => ThemeKind::HighContrast,
            _ => ThemeKind::Dark,
        };

        let colors = raw.colors.unwrap_or_default();
        let mut token_colors = Vec::new();

        if let Some(raw_tokens) = raw.token_colors {
            for rt in raw_tokens {
                let scopes = match rt.scope {
                    Some(RawScope::Single(s)) => {
                        s.split(',').map(|p| p.trim().to_string()).collect()
                    }
                    Some(RawScope::Multiple(vec)) => vec,
                    None => Vec::new(),
                };

                token_colors.push(TokenColorRule {
                    name: rt.name,
                    scope: scopes,
                    foreground: rt.settings.foreground,
                    font_style: rt.settings.font_style,
                });
            }
        }

        Ok(ColorTheme {
            name,
            kind,
            colors,
            token_colors,
        })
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
                    font_style: None,
                },
                TokenColorRule {
                    name: Some("Keyword".to_string()),
                    scope: vec!["keyword".to_string(), "storage".to_string()],
                    foreground: Some("#C586C0".to_string()),
                    font_style: None,
                },
                TokenColorRule {
                    name: Some("String".to_string()),
                    scope: vec!["string".to_string()],
                    foreground: Some("#CE9178".to_string()),
                    font_style: None,
                },
            ],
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
        assert_eq!(themes.current().kind, ThemeKind::Dark);
        assert_eq!(
            themes.current().colors.get("editor.background").map(String::as_str),
            Some("#1e1e1e")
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
        assert_eq!(themes.current().name, "Default Dark Modern");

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
        assert_eq!(themes.current().name, "Default Light Modern");
        assert_eq!(themes.current().kind, ThemeKind::Light);

        // OS dark -> preferredDarkColorTheme.
        themes
            .sync_with_configuration_and_os_appearance(&cfg, false, Some(true))
            .unwrap();
        assert_eq!(themes.current().name, "Default Dark Modern");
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
}
