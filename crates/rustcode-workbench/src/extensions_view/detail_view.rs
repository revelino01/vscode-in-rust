//! Native GPUI Extension Detail Editor Tab (`Extension: <Display Name>`).
//!
//! Renders an extension overview matching VS Code's extension editor:
//! header (icon badge, display name, publisher + verified checkmark, download count,
//! star rating, description, Install/Disable/Enable/Uninstall/Update/Pre-Release buttons),
//! `DETAILS` / `FEATURES` / `CHANGELOG` sub-tabs, Markdown renderer, and a right-hand
//! metadata sidebar (Identifier, Version, Last Updated, Size, Categories, Resources).

use parking_lot::RwLock;
use rustcode_ext_host::manifest::ExtensionManifest;
use rustcode_ext_host::marketplace::{
    detect_and_validate_icon, select_rollback_version, ExtensionEnablementState,
    ExtensionMetadata, IconFormat,
};
use rustcode_platform::render::{
    decode_png_bytes, push_label_glyph_runs, rasterize_svg, remote_image_urls, render_markdown,
    CursorShape, Edges, EventResult, FontMetrics, GlyphRun, ImageData, ImageQuad, InputEvent,
    MarkdownRenderOptions, MouseButton, Point, Quad, Rect, RemoteImage, RemoteImages, Rgba, Scene,
    View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ColorTheme;
use std::path::PathBuf;

/// README pages with more images than this show the rest as links.
pub const MAX_REMOTE_IMAGES_PER_PAGE: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExtensionDetailTab {
    #[default]
    Details,
    Features,
    Changelog,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionDetailAction {
    Install {
        extension_id: String,
    },
    Uninstall {
        extension_id: String,
    },
    Enable {
        extension_id: String,
    },
    Disable {
        extension_id: String,
    },
    Update {
        extension_id: String,
    },
    SwitchPreRelease {
        extension_id: String,
        pre_release: bool,
    },
    OpenExternalUrl(String),
}

/// Extended actions emitted by [`ExtensionDetailView`] without breaking exhaustive external
/// matches on [`ExtensionDetailAction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionDetailExtendedAction {
    InstallWithPack {
        extension_id: String,
    },
    InstallSpecificVersion {
        extension_id: String,
        version: String,
        pin: bool,
    },
    RollbackVersion {
        extension_id: String,
        target_version: String,
    },
    EnableForWorkspace {
        extension_id: String,
    },
    DisableForWorkspace {
        extension_id: String,
    },
    UnpinVersion {
        extension_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DetailClickTarget {
    Tab(ExtensionDetailTab),
    Action(ExtensionDetailAction),
    ExtendedAction(ExtensionDetailExtendedAction),
    ToggleVersionPicker,
}

/// Deterministic pleasant badge color and 2-character monogram for an extension ID.
pub fn extension_badge_style(extension_id: &str, display_name: &str) -> (Rgba, String) {
    const PALETTE: [(f32, f32, f32); 10] = [
        (0.36, 0.25, 0.82), // Deep violet (.NET / themes)
        (0.14, 0.49, 0.78), // VS Code blue
        (0.84, 0.42, 0.24), // Terracotta / Rust orange
        (0.16, 0.62, 0.47), // Emerald teal
        (0.76, 0.27, 0.45), // Rose magenta
        (0.24, 0.56, 0.34), // Forest green
        (0.66, 0.48, 0.14), // Amber gold
        (0.45, 0.33, 0.72), // Indigo
        (0.18, 0.54, 0.64), // Cyan steel
        (0.70, 0.31, 0.29), // Crimson brick
    ];
    let mut hash: u32 = 2166136261;
    for b in extension_id.to_ascii_lowercase().bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let (r, g, b) = PALETTE[(hash as usize) % PALETTE.len()];

    let label_src = if !display_name.trim().is_empty() {
        display_name.trim()
    } else {
        extension_id.split('.').next_back().unwrap_or(extension_id)
    };
    let words: Vec<&str> = label_src
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let monogram = if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('E');
        let b_ch = words[1].chars().next().unwrap_or('X');
        format!("{}{}", a.to_ascii_uppercase(), b_ch.to_ascii_uppercase())
    } else if let Some(first) = words.first() {
        let mut chars = first.chars();
        let a = chars.next().unwrap_or('E');
        let b_ch = chars.next();
        match b_ch {
            Some(c) => format!("{}{}", a.to_ascii_uppercase(), c.to_ascii_uppercase()),
            None => a.to_ascii_uppercase().to_string(),
        }
    } else {
        "EX".to_string()
    };

    (Rgba::new(r, g, b, 1.0), monogram)
}

/// Format an integer with comma thousands separators (`31769660` -> `"31,769,660"`).
pub fn format_count_with_commas(count: u64) -> String {
    let s = count.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Format a compact download count (`10105196` -> `"10.1M"`, `12500` -> `"12.5K"`).
pub fn format_compact_downloads(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

/// Format a byte count into a readable size string (`5.79 MB`).
pub fn format_byte_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.2} MB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.1} KB", bytes as f64 / KIB)
    } else {
        format!("{} B", bytes)
    }
}

fn format_iso_date(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((date_part, _)) = trimmed.split_once('T') {
        date_part.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Native GPUI view for an extension detail editor tab.
#[derive(Debug)]
pub struct ExtensionDetailView {
    pub extension_id: String,
    pub namespace: String,
    pub name: String,
    pub display_name: String,
    pub publisher_display: String,
    pub version: String,
    pub description: String,
    pub verified: bool,
    pub download_count: Option<u64>,
    pub average_rating: Option<f64>,
    pub review_count: Option<u64>,
    pub download_size_bytes: Option<u64>,
    pub last_updated: Option<String>,
    pub license: Option<String>,
    pub categories: Vec<String>,
    pub repository_url: Option<String>,
    pub issues_url: Option<String>,
    pub homepage_url: Option<String>,
    pub marketplace_url: Option<String>,
    pub installed: bool,
    pub enabled: bool,
    pub pre_release: bool,
    pub installing: bool,
    pub available_update: Option<String>,
    pub is_loading_details: bool,
    pub status_message: Option<String>,
    pub readme_md: Option<String>,
    pub changelog_md: Option<String>,
    pub manifest: Option<ExtensionManifest>,
    pub active_tab: ExtensionDetailTab,
    pub scroll_top: f32,
    pub last_action: Option<ExtensionDetailAction>,
    pub color_theme: Option<ColorTheme>,
    pub base_dir: Option<PathBuf>,
    /// Decoded PNG/SVG extension icon rendered in place of the monogram badge when loaded.
    pub icon_image: Option<ImageData>,
    /// Web images of the README and changelog that have been downloaded.
    pub remote_images: RemoteImages,
    /// Addresses found in the README and changelog, with a hash of the text they came from.
    remote_image_scan: Option<(u64, Vec<String>)>,
    /// Published versions sorted descending via strict SemVer 2.0 (for Install Specific Version / rollback).
    pub available_versions: Vec<String>,
    /// Pinned rollback version when auto-update is opted out.
    pub pinned_version: Option<String>,
    /// Optional workspace-scoped enablement state badge (`EnabledWorkspace` / `DisabledWorkspace`).
    pub workspace_enablement: Option<ExtensionEnablementState>,
    /// Whether `has_workspace` controls (`Enable (WS)` / `Disable (WS)`) should be shown.
    pub workspace_active: bool,
    pub extension_pack: Vec<String>,
    pub extension_dependencies: Vec<String>,
    /// `Some(true)` = Ed25519 signature verified, `Some(false)` = unsigned/warning, `None` = unknown.
    pub signature_verified: Option<bool>,
    pub version_picker_open: bool,
    pending_extended_action: Option<ExtensionDetailExtendedAction>,
    hovered_point: Option<Point>,
    click_targets: RwLock<Vec<(Rect, DetailClickTarget)>>,
    last_content_height: RwLock<f32>,
    last_body_height: RwLock<f32>,
}

struct DetailBodyCtx<'a> {
    clip_rect: Rect,
    theme: &'a WorkbenchThemeStyles,
    font: &'a FontMetrics,
}

impl ExtensionDetailView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        extension_id: impl Into<String>,
        display_name: impl Into<String>,
        publisher: impl Into<String>,
        version: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        let extension_id = extension_id.into();
        let (ns, name) = extension_id
            .split_once('.')
            .map(|(p, n)| (p.to_string(), n.to_string()))
            .unwrap_or_else(|| (String::new(), extension_id.clone()));
        let publisher = publisher.into();
        let marketplace_url = if !ns.is_empty() && !name.is_empty() {
            Some(format!("https://open-vsx.org/extension/{}/{}", ns, name))
        } else {
            None
        };
        Self {
            extension_id,
            namespace: ns,
            name,
            display_name: display_name.into(),
            publisher_display: publisher,
            version: version.into(),
            description: description.into(),
            verified: false,
            download_count: None,
            average_rating: None,
            review_count: None,
            download_size_bytes: None,
            last_updated: None,
            license: None,
            categories: Vec::new(),
            repository_url: None,
            issues_url: None,
            homepage_url: None,
            marketplace_url,
            installed: false,
            enabled: true,
            pre_release: false,
            installing: false,
            available_update: None,
            is_loading_details: false,
            status_message: None,
            readme_md: None,
            changelog_md: None,
            manifest: None,
            active_tab: ExtensionDetailTab::Details,
            scroll_top: 0.0,
            last_action: None,
            color_theme: None,
            base_dir: None,
            icon_image: None,
            remote_images: RemoteImages::new(),
            remote_image_scan: None,
            available_versions: Vec::new(),
            pinned_version: None,
            workspace_enablement: None,
            workspace_active: false,
            extension_pack: Vec::new(),
            extension_dependencies: Vec::new(),
            signature_verified: None,
            version_picker_open: false,
            pending_extended_action: None,
            hovered_point: None,
            click_targets: RwLock::new(Vec::new()),
            last_content_height: RwLock::new(0.0),
            last_body_height: RwLock::new(0.0),
        }
    }

    pub fn apply_metadata(&mut self, meta: &ExtensionMetadata) {
        if let Some(dn) = meta.display_name.as_deref().filter(|s| !s.trim().is_empty()) {
            self.display_name = dn.to_string();
        }
        let pub_disp = meta.publisher_display_name();
        if !pub_disp.trim().is_empty() {
            self.publisher_display = pub_disp.to_string();
        }
        if !self.installed && !meta.version.trim().is_empty() {
            self.version = meta.version.clone();
        }
        if let Some(desc) = meta.description.as_deref().filter(|s| !s.trim().is_empty()) {
            if self.description.trim().is_empty() || !self.installed {
                self.description = desc.to_string();
            }
        }
        self.verified = meta.verified;
        if meta.download_count.is_some() {
            self.download_count = meta.download_count;
        }
        if meta.average_rating.is_some() {
            self.average_rating = meta.average_rating;
        }
        if meta.review_count.is_some() {
            self.review_count = meta.review_count;
        }
        if let Some(sz) = meta.primary_download_size() {
            self.download_size_bytes = Some(sz);
        }
        if let Some(ts) = meta.timestamp.as_deref().filter(|s| !s.trim().is_empty()) {
            self.last_updated = Some(format_iso_date(ts));
        }
        if let Some(lic) = meta.license.as_deref().filter(|s| !s.trim().is_empty()) {
            self.license = Some(lic.to_string());
        }
        if !meta.categories.is_empty() {
            self.categories = meta.categories.clone();
        }
        if let Some(repo) = meta.repository.as_deref().filter(|s| !s.trim().is_empty()) {
            self.repository_url = Some(repo.to_string());
        }
        if let Some(bugs) = meta.bugs.as_deref().filter(|s| !s.trim().is_empty()) {
            self.issues_url = Some(bugs.to_string());
        }
        if let Some(home) = meta.homepage.as_deref().filter(|s| !s.trim().is_empty()) {
            self.homepage_url = Some(home.to_string());
        }
        if !meta.namespace.is_empty() && !meta.name.is_empty() {
            self.namespace = meta.namespace.clone();
            self.name = meta.name.clone();
            self.marketplace_url = Some(format!(
                "https://open-vsx.org/extension/{}/{}",
                meta.namespace, meta.name
            ));
        }
        let sorted = meta.sorted_versions_desc();
        if !sorted.is_empty() {
            self.available_versions = sorted;
        }
        if !meta.extension_pack.is_empty() {
            self.extension_pack = meta.extension_pack.clone();
        }
        if !meta.extension_dependencies.is_empty() {
            self.extension_dependencies = meta.extension_dependencies.clone();
        }
    }

    /// Validate and decode raw PNG or SVG icon bytes into `self.icon_image` for header rendering.
    pub fn set_icon_bytes(
        &mut self,
        bytes: &[u8],
        content_type: Option<&str>,
    ) -> Result<(), String> {
        let fmt = detect_and_validate_icon(bytes, content_type).map_err(|e| e.to_string())?;
        let img = match fmt {
            IconFormat::Png => decode_png_bytes(bytes)?,
            IconFormat::Svg => rasterize_svg(bytes, 76.0, 76.0, 2.0, None)?,
        };
        self.icon_image = Some(img);
        Ok(())
    }

    pub fn set_available_versions(&mut self, versions: Vec<String>) {
        self.available_versions = versions;
    }

    pub fn has_pack_or_dependencies(&self) -> bool {
        !self.extension_pack.is_empty()
            || !self.extension_dependencies.is_empty()
            || self.manifest.as_ref().is_some_and(|m| {
                !m.extension_pack.is_empty() || !m.extension_dependencies.is_empty()
            })
    }

    pub fn take_extended_action(&mut self) -> Option<ExtensionDetailExtendedAction> {
        self.pending_extended_action.take()
    }

    pub fn apply_manifest(&mut self, manifest: ExtensionManifest) {
        if self.license.is_none() {
            self.license = manifest.license.clone();
        }
        if self.categories.is_empty() && !manifest.categories.is_empty() {
            self.categories = manifest.categories.clone();
        }
        if self.repository_url.is_none() {
            if let Some(repo) = &manifest.repository {
                let url = match repo {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Object(m) => {
                        m.get("url").and_then(|v| v.as_str()).map(str::to_string)
                    }
                    _ => None,
                };
                if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
                    self.repository_url = Some(u);
                }
            }
        }
        self.manifest = Some(manifest);
    }

    pub fn take_last_action(&mut self) -> Option<ExtensionDetailAction> {
        self.last_action.take()
    }

    pub fn cursor_shape_at(&self, pos: Point) -> CursorShape {
        let targets = self.click_targets.read();
        if targets.iter().any(|(r, _)| r.contains(pos)) {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }

    fn render_star_rating_string(&self) -> Option<String> {
        let rating = self.average_rating?;
        let mut out = String::new();
        for i in 1..=5 {
            let threshold = i as f64;
            if rating >= threshold - 0.25 {
                out.push_str("$(star-full)");
            } else if rating >= threshold - 0.75 {
                out.push_str("$(star-half)");
            } else {
                out.push_str("$(star-empty)");
            }
        }
        if let Some(reviews) = self.review_count {
            out.push_str(&format!(" ({})", reviews));
        } else {
            out.push_str(&format!(" {:.1}", rating));
        }
        Some(out)
    }

    /// Web images in the README and changelog, in page order (at most 40 per page).
    pub fn remote_image_urls(&mut self) -> &[String] {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.readme_md.hash(&mut hasher);
        self.changelog_md.hash(&mut hasher);
        let key = hasher.finish();
        if self.remote_image_scan.as_ref().map(|(k, _)| *k) != Some(key) {
            let mut urls: Vec<String> = Vec::new();
            for md in [self.readme_md.as_deref(), self.changelog_md.as_deref()]
                .into_iter()
                .flatten()
            {
                for url in remote_image_urls(md) {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
            }
            urls.truncate(MAX_REMOTE_IMAGES_PER_PAGE);
            self.remote_image_scan = Some((key, urls));
        }
        self.remote_image_scan
            .as_ref()
            .map(|(_, urls)| urls.as_slice())
            .unwrap_or(&[])
    }

    /// Keep a downloaded image if this page shows it. Returns whether it was kept.
    pub fn accept_remote_image(&mut self, url: &str, image: &RemoteImage) -> bool {
        if self.remote_images.contains_key(url)
            || !self.remote_image_urls().iter().any(|u| u == url)
        {
            return false;
        }
        self.remote_images.insert(url.to_string(), image.clone());
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render_markdown_body(
        &self,
        markdown: &str,
        main_rect: Rect,
        pad_x: f32,
        safe_scroll: f32,
        ctx: &DetailBodyCtx<'_>,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, DetailClickTarget)>,
    ) -> f32 {
        let md_rect = Rect::from_xywh(
            main_rect.min_x() + pad_x,
            main_rect.min_y(),
            (main_rect.width() - pad_x * 2.0).max(80.0),
            main_rect.height(),
        );
        let opts = MarkdownRenderOptions {
            scroll_top: safe_scroll,
            padding: 12.0,
            scale_factor: 1.0,
            base_dir: self.base_dir.as_deref(),
            color_theme: self.color_theme.as_ref(),
            monospace_font: None,
            hovered_point: self.hovered_point,
            default_foreground: Some(ctx.theme.editor_foreground),
            draw_scrollbar: false,
            clip_to_bounds: false,
            remote_images: Some(&self.remote_images),
        };
        let result = render_markdown(markdown, md_rect, ctx.theme, ctx.font, &opts, scene);
        for hit in result.link_hits {
            if let Some(clipped) = hit.rect.intersect(&main_rect) {
                targets.push((
                    clipped,
                    DetailClickTarget::Action(ExtensionDetailAction::OpenExternalUrl(hit.url)),
                ));
            }
        }
        result.content_height
    }

    fn render_features_body(
        &self,
        origin: Point,
        col_w: f32,
        ctx: &DetailBodyCtx<'_>,
        scene: &mut Scene,
    ) -> f32 {
        let start_x = origin.x;
        let mut y = origin.y;
        let clip_rect = ctx.clip_rect;
        let theme = ctx.theme;
        let font = ctx.font;
        let Some(manifest) = &self.manifest else {
            let msg = if self.is_loading_details {
                "Loading feature contributions..."
            } else {
                "Install the extension or connect to the marketplace to inspect feature contributions."
            };
            scene.push_finite_text(
                GlyphRun::new(
                    msg.to_string(),
                    Point::new(start_x, y),
                    Rect::from_xywh(start_x, y, col_w, font.line_height),
                    theme.chrome.description_fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            return y + font.line_height + 12.0;
        };

        let mut any = false;
        let line_h = (font.line_height * 1.15).max(18.0);
        let h_size = (font.font_size * 1.18).max(1.0);
        let small_size = (font.font_size * 0.88).max(1.0);

        let mut draw_section = |title: &str, rows: Vec<(String, String)>, y: &mut f32| {
            if rows.is_empty() {
                return;
            }
            any = true;
            *y += 6.0;
            if *y + line_h > clip_rect.min_y() && *y < clip_rect.max_y() {
                scene.push_finite_text(
                    GlyphRun::new(
                        format!("{} ({})", title, rows.len()),
                        Point::new(start_x, *y),
                        Rect::from_xywh(start_x, *y, col_w, line_h * 1.2),
                        theme.editor_foreground,
                        h_size,
                    )
                    .with_font_metrics(font)
                    .with_style(true, false, false),
                );
            }
            *y += line_h * 1.25;
            if *y + 1.0 > clip_rect.min_y() && *y < clip_rect.max_y() {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(start_x, *y, col_w, 1.0))
                        .with_background(theme.panel_border),
                );
            }
            *y += 6.0;

            let left_w = (col_w * 0.44).clamp(110.0, 280.0);
            let right_w = (col_w - left_w - 12.0).max(60.0);
            for (id, detail) in rows {
                if *y + line_h > clip_rect.min_y() && *y < clip_rect.max_y() {
                    let left_txt = font.truncate_text_to_width(&id, left_w, small_size);
                    let right_txt = font.truncate_text_to_width(&detail, right_w, small_size);
                    scene.push_finite_text(
                        GlyphRun::new(
                            left_txt,
                            Point::new(start_x, *y),
                            Rect::from_xywh(start_x, *y, left_w, line_h),
                            theme.chrome.link_fg,
                            small_size,
                        )
                        .with_font_metrics(font),
                    );
                    scene.push_finite_text(
                        GlyphRun::new(
                            right_txt,
                            Point::new(start_x + left_w + 12.0, *y),
                            Rect::from_xywh(start_x + left_w + 12.0, *y, right_w, line_h),
                            theme.editor_foreground,
                            small_size,
                        )
                        .with_font_metrics(font),
                    );
                }
                *y += line_h + 2.0;
            }
            *y += 10.0;
        };

        if let Some(c) = &manifest.contributes {
            if let Some(cmds) = &c.commands {
                let rows = cmds
                    .iter()
                    .map(|cmd| {
                        let label = match &cmd.category {
                            Some(cat) if !cat.is_empty() => format!("{}: {}", cat, cmd.title),
                            _ => cmd.title.clone(),
                        };
                        (cmd.command.clone(), label)
                    })
                    .collect();
                draw_section("Commands", rows, &mut y);
            }
            if let Some(langs) = &c.languages {
                let rows = langs
                    .iter()
                    .map(|l| (l.id.clone(), l.extensions.join(", ")))
                    .collect();
                draw_section("Languages", rows, &mut y);
            }
            if let Some(themes) = &c.themes {
                let rows = themes
                    .iter()
                    .map(|t| (t.label.clone(), t.ui_theme.clone()))
                    .collect();
                draw_section("Color Themes", rows, &mut y);
            }
            if let Some(icons) = &c.icon_themes {
                let rows = icons
                    .iter()
                    .map(|i| (i.id.clone(), i.label.clone()))
                    .collect();
                draw_section("File Icon Themes", rows, &mut y);
            }
            if let Some(grammars) = &c.grammars {
                let rows = grammars
                    .iter()
                    .map(|g| {
                        (
                            if g.language.is_empty() {
                                "(embedded)".to_string()
                            } else {
                                g.language.clone()
                            },
                            g.scope_name.clone().unwrap_or_else(|| g.path.clone()),
                        )
                    })
                    .collect();
                draw_section("Syntax Grammars", rows, &mut y);
            }
            if let Some(keys) = &c.keybindings {
                let rows = keys
                    .iter()
                    .map(|k| (k.key.clone(), k.command.clone()))
                    .collect();
                draw_section("Keybindings", rows, &mut y);
            }
            if let Some(cfg) = &c.configuration {
                let mut rows = Vec::new();
                let schemas: Vec<&serde_json::Value> = match cfg {
                    serde_json::Value::Array(arr) => arr.iter().collect(),
                    obj @ serde_json::Value::Object(_) => vec![obj],
                    _ => Vec::new(),
                };
                for schema in schemas {
                    if let Some(props) = schema.get("properties").and_then(|v| v.as_object()) {
                        for (k, def) in props {
                            let desc = def
                                .get("description")
                                .or_else(|| def.get("markdownDescription"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            rows.push((k.clone(), desc));
                        }
                    }
                }
                rows.sort_by(|a, b| a.0.cmp(&b.0));
                draw_section("Settings", rows, &mut y);
            }
        }

        if !manifest.extension_pack.is_empty() {
            let rows = manifest
                .extension_pack
                .iter()
                .map(|id| (id.clone(), "Bundled extension".to_string()))
                .collect();
            draw_section("Extension Pack", rows, &mut y);
        }
        if !manifest.extension_dependencies.is_empty() {
            let rows = manifest
                .extension_dependencies
                .iter()
                .map(|id| (id.clone(), "Required dependency".to_string()))
                .collect();
            draw_section("Dependencies", rows, &mut y);
        }

        if !any {
            scene.push_finite_text(
                GlyphRun::new(
                    "No declarative feature contributions declared in package.json.".to_string(),
                    Point::new(start_x, y),
                    Rect::from_xywh(start_x, y, col_w, font.line_height),
                    theme.chrome.description_fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            y += font.line_height + 12.0;
        }
        y
    }

    fn render_sidebar(
        &self,
        sidebar_rect: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, DetailClickTarget)>,
    ) {
        scene.push_finite_quad(
            Quad::new(sidebar_rect)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 0.0, 1.0)),
        );
        scene.push_clip(sidebar_rect);

        let x = sidebar_rect.min_x() + 18.0;
        let w = (sidebar_rect.width() - 32.0).max(60.0);
        let mut y = sidebar_rect.min_y() + 16.0;
        let heading_sz = (font.font_size * 0.96).max(1.0);
        let label_sz = (font.font_size * 0.84).max(1.0);
        let row_h = (font.line_height * 1.08).max(17.0);
        let key_w = (w * 0.44).clamp(72.0, 108.0);
        let val_w = (w - key_w - 6.0).max(40.0);

        let draw_heading = |title: &str, y: &mut f32, scene: &mut Scene| {
            scene.push_finite_text(
                GlyphRun::new(
                    title.to_string(),
                    Point::new(x, *y),
                    Rect::from_xywh(x, *y, w, row_h),
                    theme.editor_foreground,
                    heading_sz,
                )
                .with_font_metrics(font)
                .with_style(true, false, false),
            );
            *y += row_h + 6.0;
        };

        let draw_kv = |key: &str, val: &str, y: &mut f32, scene: &mut Scene| {
            let k_txt = font.truncate_text_to_width(key, key_w, label_sz);
            scene.push_finite_text(
                GlyphRun::new(
                    k_txt,
                    Point::new(x, *y),
                    Rect::from_xywh(x, *y, key_w, row_h),
                    theme.chrome.description_fg,
                    label_sz,
                )
                .with_font_metrics(font),
            );
            let wrapped_val = wrap_text_lines(val, val_w, font, label_sz);
            for line in wrapped_val {
                scene.push_finite_text(
                    GlyphRun::new(
                        line,
                        Point::new(x + key_w + 6.0, *y),
                        Rect::from_xywh(x + key_w + 6.0, *y, val_w, row_h),
                        theme.editor_foreground,
                        label_sz,
                    )
                    .with_font_metrics(font),
                );
                *y += row_h;
            }
            *y += 2.0;
        };

        // 1. Installation / More Info
        draw_heading(
            if self.installed {
                "Installation"
            } else {
                "More Info"
            },
            &mut y,
            scene,
        );
        draw_kv("Identifier", &self.extension_id, &mut y, scene);
        draw_kv("Version", &self.version, &mut y, scene);
        if let Some(updated) = &self.last_updated {
            draw_kv("Last Updated", updated, &mut y, scene);
        }
        if let Some(size_bytes) = self.download_size_bytes {
            draw_kv("Size", &format_byte_size(size_bytes), &mut y, scene);
        }
        let status_val = if self.installing {
            "Installing..."
        } else if self.installed {
            match self.workspace_enablement {
                Some(ExtensionEnablementState::EnabledWorkspace) => "Enabled (Workspace)",
                Some(ExtensionEnablementState::DisabledWorkspace) => "Disabled (Workspace)",
                _ if self.enabled => "Installed",
                _ => "Disabled",
            }
        } else {
            "Not Installed"
        };
        draw_kv("Status", status_val, &mut y, scene);
        if let Some(pin) = &self.pinned_version {
            draw_kv("Auto-Update", &format!("Pinned (v{})", pin), &mut y, scene);
        }
        if let Some(verified_sig) = self.signature_verified {
            draw_kv(
                "Signature",
                if verified_sig {
                    "Verified (Ed25519)"
                } else {
                    "Unsigned"
                },
                &mut y,
                scene,
            );
        }
        y += 10.0;

        // 2. Marketplace
        draw_heading("Marketplace", &mut y, scene);
        draw_kv("Publisher", &self.publisher_display, &mut y, scene);
        if let Some(dl) = self.download_count {
            draw_kv("Downloads", &format_count_with_commas(dl), &mut y, scene);
        }
        if let Some(rating) = self.average_rating {
            let r_txt = match self.review_count {
                Some(rc) => format!("{:.1} / 5 ({})", rating, rc),
                None => format!("{:.1} / 5", rating),
            };
            draw_kv("Rating", &r_txt, &mut y, scene);
        }
        if let Some(lic) = &self.license {
            draw_kv("License", lic, &mut y, scene);
        }
        y += 10.0;

        // 3. Categories
        if !self.categories.is_empty() {
            draw_heading("Categories", &mut y, scene);
            let mut chip_x = x;
            let chip_h = 20.0;
            for cat in &self.categories {
                let chip_w = (font.text_width_sized(cat, label_sz) + 14.0).min(w);
                if chip_x + chip_w > x + w && chip_x > x {
                    chip_x = x;
                    y += chip_h + 6.0;
                }
                let chip_rect = Rect::from_xywh(chip_x, y, chip_w, chip_h);
                scene.push_finite_quad(
                    Quad::new(chip_rect)
                        .with_background(theme.panel_bg)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(3.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        font.truncate_text_to_width(cat, (chip_w - 10.0).max(10.0), label_sz),
                        Point::new(chip_x + 7.0, y + 2.0),
                        chip_rect,
                        theme.editor_foreground,
                        label_sz,
                    )
                    .with_font_metrics(font),
                );
                chip_x += chip_w + 6.0;
            }
            y += chip_h + 14.0;
        }

        // 4. Resources
        let mut resources: Vec<(&str, &str)> = Vec::new();
        if let Some(u) = self.repository_url.as_deref() {
            resources.push(("$(repo) Repository", u));
        }
        if let Some(u) = self.issues_url.as_deref() {
            resources.push(("$(issues) Issues", u));
        }
        if let Some(u) = self.homepage_url.as_deref() {
            resources.push(("$(globe) Homepage", u));
        }
        if let Some(u) = self.marketplace_url.as_deref() {
            resources.push(("$(link-external) Marketplace", u));
        }
        if !resources.is_empty() {
            draw_heading("Resources", &mut y, scene);
            for (label, url) in resources {
                let link_rect = Rect::from_xywh(x, y, w, row_h);
                let _ = push_label_glyph_runs(
                    scene,
                    label,
                    Point::new(x, y),
                    link_rect,
                    font,
                    label_sz,
                    theme.chrome.link_fg,
                    false,
                    false,
                    false,
                );
                if let Some(clipped) = link_rect.intersect(&sidebar_rect) {
                    targets.push((
                        clipped,
                        DetailClickTarget::Action(ExtensionDetailAction::OpenExternalUrl(
                            url.to_string(),
                        )),
                    ));
                }
                y += row_h + 3.0;
            }
        }

        scene.pop_clip();
    }
}

impl View for ExtensionDetailView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        let mut targets = Vec::new();
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let pad_x = 28.0;
        let pad_top = 20.0;
        let header_h = if self.status_message.is_some() {
            144.0
        } else {
            124.0
        };
        let header_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);

        // --- 1. Header ---
        let icon_size = 76.0;
        let icon_rect = Rect::from_xywh(
            header_rect.min_x() + pad_x,
            header_rect.min_y() + pad_top,
            icon_size,
            icon_size,
        );
        if let Some(icon_img) = &self.icon_image {
            scene.push_finite_image(ImageQuad::new(icon_rect, icon_img.clone()));
        } else {
            let (badge_bg, monogram) = extension_badge_style(&self.extension_id, &self.display_name);
            scene.push_finite_quad(
                Quad::new(icon_rect)
                    .with_background(badge_bg)
                    .with_corner_radius(10.0),
            );
            let mono_sz = (font.font_size * 2.0).max(16.0);
            let mono_w = font.text_width_sized(&monogram, mono_sz);
            scene.push_finite_text(
                GlyphRun::new(
                    monogram,
                    Point::new(
                        icon_rect.min_x() + ((icon_size - mono_w) * 0.5).max(4.0),
                        icon_rect.min_y() + ((icon_size - mono_sz * 1.2) * 0.5).max(8.0),
                    ),
                    icon_rect,
                    Rgba::new(1.0, 1.0, 1.0, 1.0),
                    mono_sz,
                )
                .with_font_metrics(font)
                .with_style(true, false, false),
            );
        }

        let info_x = icon_rect.max_x() + 20.0;
        let info_w = (bounds.max_x() - info_x - pad_x).max(120.0);
        let mut hy = header_rect.min_y() + pad_top;

        // Title + version pill
        let title_sz = (font.font_size * 1.6).max(16.0);
        let title_h = (font.line_height * 1.45).max(24.0);
        let ver_badge = if self.pre_release {
            format!("v{} Pre-Release", self.version)
        } else {
            format!("v{}", self.version)
        };
        let ver_sz = (font.font_size * 0.78).max(10.0);
        let ver_w = font.text_width_sized(&ver_badge, ver_sz) + 14.0;
        let title_max_w = (info_w - ver_w - 10.0).max(60.0);
        // The title is drawn bold, so measure (and truncate) it bold or the badge overlaps it.
        let bold_w = |t: &str| font.measure_styled_text(t, &font.font_family, title_sz, true, false);
        let mut title_txt = self.display_name.clone();
        let mut fit_w = title_max_w;
        while bold_w(&title_txt) > title_max_w && fit_w > 8.0 {
            fit_w -= (bold_w(&title_txt) - title_max_w).max(4.0);
            title_txt = font.truncate_text_to_width(&self.display_name, fit_w, title_sz);
        }
        let title_drawn_w = bold_w(&title_txt);
        scene.push_finite_text(
            GlyphRun::new(
                title_txt,
                Point::new(info_x, hy),
                Rect::from_xywh(info_x, hy, title_max_w, title_h),
                theme.editor_foreground,
                title_sz,
            )
            .with_font_metrics(font)
            .with_style(true, false, false),
        );
        let ver_rect = Rect::from_xywh(
            (info_x + title_drawn_w + 10.0).min(bounds.max_x() - pad_x - ver_w),
            hy + 4.0,
            ver_w,
            18.0,
        );
        scene.push_finite_quad(
            Quad::new(ver_rect)
                .with_background(theme.panel_bg)
                .with_border(theme.panel_border, 1.0)
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(
            GlyphRun::new(
                ver_badge,
                Point::new(ver_rect.min_x() + 7.0, ver_rect.min_y() + 2.0),
                ver_rect,
                theme.chrome.description_fg,
                ver_sz,
            )
            .with_font_metrics(font),
        );
        hy += title_h + 2.0;

        // Subtitle row: Publisher + verified badge | downloads | star rating
        let sub_sz = (font.font_size * 0.9).max(11.0);
        let sub_h = (font.line_height * 1.05).max(18.0);
        let mut sx = info_x;

        let pub_w = font.text_width_sized(&self.publisher_display, sub_sz);
        scene.push_finite_text(
            GlyphRun::new(
                self.publisher_display.clone(),
                Point::new(sx, hy),
                Rect::from_xywh(sx, hy, pub_w + 6.0, sub_h),
                theme.editor_foreground,
                sub_sz,
            )
            .with_font_metrics(font),
        );
        sx += pub_w + 6.0;

        if self.verified {
            let v_rect = Rect::from_xywh(sx, hy, 18.0, sub_h);
            let _ = push_label_glyph_runs(
                scene,
                "$(verified-filled)",
                Point::new(sx, hy),
                v_rect,
                font,
                sub_sz,
                theme.chrome.link_fg,
                false,
                false,
                false,
            );
            sx += 18.0;
        }

        if let Some(dl) = self.download_count {
            let sep_rect = Rect::from_xywh(sx + 4.0, hy, 10.0, sub_h);
            scene.push_finite_text(
                GlyphRun::new(
                    "|".to_string(),
                    Point::new(sx + 4.0, hy),
                    sep_rect,
                    theme.panel_border,
                    sub_sz,
                )
                .with_font_metrics(font),
            );
            sx += 16.0;
            let dl_str = format!("$(cloud-download) {}", format_count_with_commas(dl));
            let dl_w = font.text_width_sized(&format!("X {}", format_count_with_commas(dl)), sub_sz) + 10.0;
            let dl_rect = Rect::from_xywh(sx, hy, dl_w, sub_h);
            let _ = push_label_glyph_runs(
                scene,
                &dl_str,
                Point::new(sx, hy),
                dl_rect,
                font,
                sub_sz,
                theme.chrome.description_fg,
                false,
                false,
                false,
            );
            sx += dl_w + 4.0;
        }

        if let Some(stars) = self.render_star_rating_string() {
            scene.push_finite_text(
                GlyphRun::new(
                    "|".to_string(),
                    Point::new(sx + 2.0, hy),
                    Rect::from_xywh(sx + 2.0, hy, 10.0, sub_h),
                    theme.panel_border,
                    sub_sz,
                )
                .with_font_metrics(font),
            );
            sx += 14.0;
            let star_color = Rgba::new(0.95, 0.68, 0.22, 1.0);
            let star_rect = Rect::from_xywh(sx, hy, (bounds.max_x() - sx - pad_x).max(40.0), sub_h);
            let _ = push_label_glyph_runs(
                scene,
                &stars,
                Point::new(sx, hy),
                star_rect,
                font,
                sub_sz,
                star_color,
                false,
                false,
                false,
            );
        }
        hy += sub_h + 3.0;

        // Short description
        let desc_sz = (font.font_size * 0.92).max(11.0);
        let desc_txt = font.truncate_text_to_width(&self.description, info_w, desc_sz);
        scene.push_finite_text(
            GlyphRun::new(
                desc_txt,
                Point::new(info_x, hy),
                Rect::from_xywh(info_x, hy, info_w, font.line_height),
                theme.chrome.description_fg,
                desc_sz,
            )
            .with_font_metrics(font),
        );
        hy += font.line_height + 8.0;

        // Action buttons
        let mut bx = info_x;
        let btn_h = 24.0;
        let btn_sz = (font.font_size * 0.85).max(11.0);
        let mut push_btn = |label: &str,
                            primary: bool,
                            danger: bool,
                            action: Option<ExtensionDetailAction>| {
            let bw = (font.text_width_sized(label, btn_sz) + 22.0).max(68.0);
            let rect = Rect::from_xywh(bx, hy, bw, btn_h);
            let (bg, fg, border) = if primary {
                (
                    theme.widgets.button_bg,
                    theme.chrome.button_fg,
                    theme.chrome.button_border,
                )
            } else if danger {
                (
                    theme.widgets.button_secondary_bg,
                    theme.chrome.button_secondary_fg,
                    theme.editor_error_foreground,
                )
            } else {
                (
                    theme.widgets.button_secondary_bg,
                    theme.chrome.button_secondary_fg,
                    theme.panel_border,
                )
            };
            scene.push_finite_quad(
                Quad::new(rect)
                    .with_background(bg)
                    .with_border(border, 1.0)
                    .with_corner_radius(3.0),
            );
            let text_w = font.text_width_sized(label, btn_sz);
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(rect.min_x() + ((bw - text_w) * 0.5).max(6.0), hy + 4.0),
                    rect,
                    fg,
                    btn_sz,
                )
                .with_font_metrics(font),
            );
            if let Some(act) = action {
                targets.push((rect, DetailClickTarget::Action(act)));
            }
            bx += bw + 8.0;
        };

        if self.installing {
            push_btn("Installing...", false, false, None);
        } else if self.installed {
            if self.enabled {
                push_btn(
                    "Disable",
                    false,
                    false,
                    Some(ExtensionDetailAction::Disable {
                        extension_id: self.extension_id.clone(),
                    }),
                );
            } else {
                push_btn(
                    "Enable",
                    true,
                    false,
                    Some(ExtensionDetailAction::Enable {
                        extension_id: self.extension_id.clone(),
                    }),
                );
            }
            push_btn(
                "Uninstall",
                false,
                true,
                Some(ExtensionDetailAction::Uninstall {
                    extension_id: self.extension_id.clone(),
                }),
            );
            if let Some(upd) = &self.available_update {
                let lbl = format!("Update to v{}", upd);
                push_btn(
                    &lbl,
                    true,
                    false,
                    Some(ExtensionDetailAction::Update {
                        extension_id: self.extension_id.clone(),
                    }),
                );
            }
            let pre_lbl = if self.pre_release {
                "Switch to Release"
            } else {
                "Switch to Pre-Release"
            };
            push_btn(
                pre_lbl,
                false,
                false,
                Some(ExtensionDetailAction::SwitchPreRelease {
                    extension_id: self.extension_id.clone(),
                    pre_release: !self.pre_release,
                }),
            );
        } else {
            push_btn(
                "Install",
                true,
                false,
                Some(ExtensionDetailAction::Install {
                    extension_id: self.extension_id.clone(),
                }),
            );
        }

        let mut push_ext_btn = |label: &str, primary: bool, target: DetailClickTarget| {
            let bw = (font.text_width_sized(label, btn_sz) + 18.0).max(64.0);
            if bx + bw > bounds.max_x() - 10.0 {
                return None;
            }
            let rect = Rect::from_xywh(bx, hy, bw, btn_h);
            let (bg, fg, border) = if primary {
                (
                    theme.widgets.button_bg,
                    theme.chrome.button_fg,
                    theme.chrome.button_border,
                )
            } else {
                (
                    theme.widgets.button_secondary_bg,
                    theme.chrome.button_secondary_fg,
                    theme.panel_border,
                )
            };
            scene.push_finite_quad(
                Quad::new(rect)
                    .with_background(bg)
                    .with_border(border, 1.0)
                    .with_corner_radius(3.0),
            );
            let text_w = font.text_width_sized(label, btn_sz);
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(rect.min_x() + ((bw - text_w) * 0.5).max(5.0), hy + 4.0),
                    rect,
                    fg,
                    btn_sz,
                )
                .with_font_metrics(font),
            );
            targets.push((rect, target));
            bx += bw + 8.0;
            Some(rect)
        };

        let mut version_btn_rect: Option<Rect> = None;
        if !self.installing {
            if !self.installed && self.has_pack_or_dependencies() {
                push_ext_btn(
                    "Install Pack",
                    false,
                    DetailClickTarget::ExtendedAction(
                        ExtensionDetailExtendedAction::InstallWithPack {
                            extension_id: self.extension_id.clone(),
                        },
                    ),
                );
            }
            if self.installed && (self.workspace_active || self.workspace_enablement.is_some()) {
                let is_ws_enabled = self
                    .workspace_enablement
                    .map(|s| s.is_enabled())
                    .unwrap_or(self.enabled);
                if is_ws_enabled {
                    push_ext_btn(
                        "Disable (WS)",
                        false,
                        DetailClickTarget::ExtendedAction(
                            ExtensionDetailExtendedAction::DisableForWorkspace {
                                extension_id: self.extension_id.clone(),
                            },
                        ),
                    );
                } else {
                    push_ext_btn(
                        "Enable (WS)",
                        false,
                        DetailClickTarget::ExtendedAction(
                            ExtensionDetailExtendedAction::EnableForWorkspace {
                                extension_id: self.extension_id.clone(),
                            },
                        ),
                    );
                }
            }
            if self.available_versions.len() > 1 {
                version_btn_rect = push_ext_btn(
                    "Versions...",
                    false,
                    DetailClickTarget::ToggleVersionPicker,
                );
                if self.installed {
                    if let Some(prev) =
                        select_rollback_version(&self.available_versions, &self.version)
                    {
                        push_ext_btn(
                            &format!("Rollback v{}", prev),
                            false,
                            DetailClickTarget::ExtendedAction(
                                ExtensionDetailExtendedAction::RollbackVersion {
                                    extension_id: self.extension_id.clone(),
                                    target_version: prev,
                                },
                            ),
                        );
                    }
                }
            }
            if self.installed && self.pinned_version.is_some() {
                push_ext_btn(
                    "Unpin",
                    false,
                    DetailClickTarget::ExtendedAction(
                        ExtensionDetailExtendedAction::UnpinVersion {
                            extension_id: self.extension_id.clone(),
                        },
                    ),
                );
            }
        }

        if let Some(status) = &self.status_message {
            let sy = hy + btn_h + 6.0;
            let status_txt = font.truncate_text_to_width(status, info_w, btn_sz);
            let is_err = status.to_ascii_lowercase().contains("fail")
                || status.to_ascii_lowercase().contains("error");
            scene.push_finite_text(
                GlyphRun::new(
                    status_txt,
                    Point::new(info_x, sy),
                    Rect::from_xywh(info_x, sy, info_w, font.line_height),
                    if is_err {
                        theme.editor_error_foreground
                    } else {
                        theme.editor_info_foreground
                    },
                    btn_sz,
                )
                .with_font_metrics(font),
            );
        }

        // --- 2. Sub-Tab Bar (DETAILS | FEATURES | CHANGELOG) ---
        let tab_bar_h = 32.0;
        let tab_bar_rect = Rect::from_xywh(
            bounds.min_x(),
            header_rect.max_y(),
            bounds.width(),
            tab_bar_h,
        );
        scene.push_finite_quad(
            Quad::new(tab_bar_rect)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );
        let tab_sz = (font.font_size * 0.84).max(11.0);
        let mut tx = bounds.min_x() + pad_x;
        for (tab, label) in [
            (ExtensionDetailTab::Details, "DETAILS"),
            (ExtensionDetailTab::Features, "FEATURES"),
            (ExtensionDetailTab::Changelog, "CHANGELOG"),
        ] {
            let tw = font.text_width_sized(label, tab_sz) + 16.0;
            let trect = Rect::from_xywh(tx, tab_bar_rect.min_y(), tw, tab_bar_h);
            let is_active = self.active_tab == tab;
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(tx + 8.0, tab_bar_rect.min_y() + 8.0),
                    trect,
                    if is_active {
                        theme.editor_foreground
                    } else {
                        theme.chrome.panel_title_inactive_fg
                    },
                    tab_sz,
                )
                .with_font_metrics(font)
                .with_style(is_active, false, false),
            );
            if is_active {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(
                        tx + 4.0,
                        tab_bar_rect.max_y() - 2.0,
                        (tw - 8.0).max(8.0),
                        2.0,
                    ))
                    .with_background(theme.focus_border),
                );
            }
            targets.push((trect, DetailClickTarget::Tab(tab)));
            tx += tw + 8.0;
        }

        // --- 3. Two-Column Body ---
        let body_y = tab_bar_rect.max_y();
        let body_h = (bounds.max_y() - body_y).max(0.0);
        let show_sidebar = bounds.width() >= 580.0;
        let sidebar_w = if show_sidebar { 244.0 } else { 0.0 };
        let main_rect = Rect::from_xywh(
            bounds.min_x(),
            body_y,
            (bounds.width() - sidebar_w).max(0.0),
            body_h,
        );

        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };

        scene.push_clip(main_rect);
        let content_x = main_rect.min_x() + pad_x;
        let content_w = (main_rect.width() - pad_x * 2.0).max(80.0);
        let content_start_y = main_rect.min_y() + 18.0 - safe_scroll;
        let content_origin = Point::new(content_x, content_start_y);
        let body_ctx = DetailBodyCtx {
            clip_rect: main_rect,
            theme,
            font,
        };
        let total_content_h = match self.active_tab {
            ExtensionDetailTab::Details => {
                if let Some(md) = self.readme_md.as_deref().filter(|s| !s.trim().is_empty()) {
                    self.render_markdown_body(
                        md,
                        main_rect,
                        pad_x,
                        safe_scroll,
                        &body_ctx,
                        scene,
                        &mut targets,
                    ) + 24.0
                } else if self.is_loading_details {
                    let msg_rect = Rect::from_xywh(content_x, content_start_y, content_w, font.line_height);
                    let _ = push_label_glyph_runs(
                        scene,
                        "$(loading) Loading extension details from marketplace...",
                        Point::new(content_x, content_start_y),
                        msg_rect,
                        font,
                        font.font_size,
                        theme.chrome.description_fg,
                        false,
                        false,
                        false,
                    );
                    font.line_height + 60.0
                } else {
                    let fallback = format!(
                        "# {}\n\n{}\n\nIdentifier: `{}`",
                        self.display_name, self.description, self.extension_id
                    );
                    self.render_markdown_body(
                        &fallback,
                        main_rect,
                        pad_x,
                        safe_scroll,
                        &body_ctx,
                        scene,
                        &mut targets,
                    ) + 24.0
                }
            }
            ExtensionDetailTab::Features => {
                let end_y = self.render_features_body(content_origin, content_w, &body_ctx, scene);
                ((end_y - content_start_y) + 36.0).max(0.0)
            }
            ExtensionDetailTab::Changelog => {
                if let Some(md) = self.changelog_md.as_deref().filter(|s| !s.trim().is_empty()) {
                    self.render_markdown_body(
                        md,
                        main_rect,
                        pad_x,
                        safe_scroll,
                        &body_ctx,
                        scene,
                        &mut targets,
                    ) + 24.0
                } else if self.is_loading_details {
                    let msg_rect = Rect::from_xywh(content_x, content_start_y, content_w, font.line_height);
                    let _ = push_label_glyph_runs(
                        scene,
                        "$(loading) Loading changelog...",
                        Point::new(content_x, content_start_y),
                        msg_rect,
                        font,
                        font.font_size,
                        theme.chrome.description_fg,
                        false,
                        false,
                        false,
                    );
                    font.line_height + 60.0
                } else {
                    scene.push_finite_text(
                        GlyphRun::new(
                            "No changelog provided for this extension.".to_string(),
                            Point::new(content_x, content_start_y),
                            Rect::from_xywh(content_x, content_start_y, content_w, font.line_height),
                            theme.chrome.description_fg,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                    font.line_height + 60.0
                }
            }
        };

        *self.last_content_height.write() = total_content_h.max(0.0);
        *self.last_body_height.write() = body_h;
        theme.push_scrollbar(scene, main_rect, total_content_h, safe_scroll);
        scene.pop_clip();

        if show_sidebar {
            let sidebar_rect = Rect::from_xywh(main_rect.max_x(), body_y, sidebar_w, body_h);
            self.render_sidebar(sidebar_rect, theme, font, scene, &mut targets);
        }

        // Floating version picker popup (rendered last for top z-order)
        if self.version_picker_open && !self.available_versions.is_empty() {
            let anchor = version_btn_rect.unwrap_or_else(|| {
                Rect::from_xywh(info_x, hy, 120.0, btn_h)
            });
            let visible_count = self.available_versions.len().min(10);
            let item_h = 22.0;
            let menu_w = 150.0;
            let menu_h = visible_count as f32 * item_h + 8.0;
            let menu_x = anchor.min_x().min((bounds.max_x() - menu_w - 8.0).max(bounds.min_x()));
            let menu_rect = Rect::from_xywh(menu_x, anchor.max_y() + 2.0, menu_w, menu_h);
            scene.push_finite_quad(
                Quad::new(menu_rect)
                    .with_background(theme.widgets.menu_bg)
                    .with_border(theme.widgets.menu_border, 1.0)
                    .with_corner_radius(4.0),
            );
            for (idx, ver) in self.available_versions.iter().take(visible_count).enumerate() {
                let iy = menu_rect.min_y() + 4.0 + idx as f32 * item_h;
                let item_rect = Rect::from_xywh(menu_rect.min_x() + 2.0, iy, menu_w - 4.0, item_h);
                let label = if ver == &self.version {
                    format!("v{} (current)", ver)
                } else {
                    format!("v{}", ver)
                };
                scene.push_finite_text(
                    GlyphRun::new(
                        label,
                        Point::new(item_rect.min_x() + 8.0, iy + 3.0),
                        item_rect,
                        theme.widgets.menu_fg,
                        btn_sz,
                    )
                    .with_font_metrics(font),
                );
                targets.push((
                    item_rect,
                    DetailClickTarget::ExtendedAction(
                        ExtensionDetailExtendedAction::InstallSpecificVersion {
                            extension_id: self.extension_id.clone(),
                            version: ver.clone(),
                            pin: true,
                        },
                    ),
                ));
            }
        }

        scene.pop_clip();
        *self.click_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let matched = self
                    .click_targets
                    .read()
                    .iter()
                    .rev()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, t)| t.clone());
                match matched {
                    Some(DetailClickTarget::ToggleVersionPicker) => {
                        self.version_picker_open = !self.version_picker_open;
                        EventResult::Consumed
                    }
                    Some(DetailClickTarget::ExtendedAction(ext_action)) => {
                        self.version_picker_open = false;
                        self.pending_extended_action = Some(ext_action);
                        EventResult::Consumed
                    }
                    Some(DetailClickTarget::Tab(tab)) => {
                        self.version_picker_open = false;
                        if self.active_tab != tab {
                            self.active_tab = tab;
                            self.scroll_top = 0.0;
                        }
                        EventResult::Consumed
                    }
                    Some(DetailClickTarget::Action(action)) => {
                        self.version_picker_open = false;
                        self.last_action = Some(action);
                        EventResult::Consumed
                    }
                    None => {
                        self.version_picker_open = false;
                        EventResult::Consumed
                    }
                }
            }
            InputEvent::MouseMove(mouse) => {
                self.hovered_point = bounds.contains(mouse.position).then_some(mouse.position);
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) || !scroll.delta_y.is_finite() {
                    return EventResult::Ignored;
                }
                let content_h = *self.last_content_height.read();
                let body_h = *self.last_body_height.read();
                let max_scroll = (content_h - body_h).max(0.0);
                let cur = if self.scroll_top.is_finite() {
                    self.scroll_top
                } else {
                    0.0
                };
                self.scroll_top = (cur - scroll.delta_y).clamp(0.0, max_scroll);
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

/// Break a word wider than `max_width` (such as a long extension identifier) into pieces that
/// fit, preferring to break after `.`, `-` or `_`.
fn split_long_word(word: &str, max_width: f32, font: &FontMetrics, font_size: f32) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut rest = word;
    while !rest.is_empty() && font.text_width_sized(rest, font_size) > max_width {
        let mut fit_end = 0;
        let mut break_end = 0;
        for (idx, ch) in rest.char_indices() {
            let end = idx + ch.len_utf8();
            if font.text_width_sized(&rest[..end], font_size) > max_width {
                break;
            }
            fit_end = end;
            if matches!(ch, '.' | '-' | '_') {
                break_end = end;
            }
        }
        let cut = if break_end > 0 { break_end } else { fit_end };
        let cut = if cut == 0 {
            rest.chars().next().map_or(rest.len(), char::len_utf8)
        } else {
            cut
        };
        pieces.push(rest[..cut].to_string());
        rest = &rest[cut..];
    }
    if !rest.is_empty() {
        pieces.push(rest.to_string());
    }
    pieces
}

fn wrap_text_lines(text: &str, max_width: f32, font: &FontMetrics, font_size: f32) -> Vec<String> {
    if text.is_empty() || !max_width.is_finite() || max_width <= 20.0 {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace().flat_map(|w| split_long_word(w, max_width, font, font_size)) {
        let word = word.as_str();
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{} {}", current, word)
        };
        if font.text_width_sized(&candidate, font_size) <= max_width || current.is_empty() {
            current = candidate;
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_ext_host::manifest::{
        ContributedCommand, Contributions, ExtensionManifest, LanguageContribution, ThemeContribution,
    };
    use rustcode_platform::render::{MouseEvent, ScrollEvent};
    use std::collections::HashMap;

    #[test]
    fn detail_header_keeps_version_badge_clear_of_title_and_wraps_long_id() {
        let view = ExtensionDetailView::new(
            "dracula-theme.theme-dracula-with-a-very-long-identifier",
            "Dracula Theme Official",
            "Dracula Theme",
            "2.25.1",
            "Official Dracula Theme.",
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 700.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        let runs = scene.glyph_runs();
        let title = runs.iter().find(|r| r.text == "Dracula Theme Official").unwrap();
        let badge = runs.iter().find(|r| r.text == "v2.25.1").unwrap();
        let title_end = title.origin.x
            + font.measure_styled_text(&title.text, &font.font_family, title.font_size, true, false);
        assert!(badge.origin.x > title_end, "badge starts after the bold title");

        // The identifier wraps inside the More Info column instead of running off the edge.
        let id_parts: Vec<&&GlyphRun> = runs
            .iter()
            .filter(|r| r.text.contains("dracula") && r.text != title.text)
            .collect();
        let joined: String = id_parts.iter().map(|r| r.text.as_str()).collect();
        assert!(joined.contains("dracula-theme.theme-dracula-with-a-very-long-identifier"));
        assert!(id_parts.iter().all(|r| r.origin.x
            + font.text_width_sized(&r.text, r.font_size)
            <= bounds.max_x() + 0.5));
    }

    #[test]
    fn test_extension_detail_view_render_tabs_actions_and_scroll() {
        let mut view = ExtensionDetailView::new(
            "esbenp.prettier-vscode",
            "Prettier - Code formatter",
            "esbenp",
            "12.4.0",
            "Code formatter using prettier",
        );
        let mut sizes = HashMap::new();
        sizes.insert("universal".to_string(), 3_643_663u64);
        view.apply_metadata(&ExtensionMetadata {
            namespace: "esbenp".to_string(),
            namespace_display_name: Some("Prettier".to_string()),
            name: "prettier-vscode".to_string(),
            version: "12.4.0".to_string(),
            display_name: Some("Prettier - Code formatter".to_string()),
            description: Some("Code formatter using prettier".to_string()),
            verified: true,
            download_count: Some(10_105_196),
            average_rating: Some(4.4),
            review_count: Some(17),
            download_sizes: Some(sizes),
            categories: vec!["Formatters".to_string()],
            license: Some("MIT".to_string()),
            repository: Some("https://github.com/prettier/prettier-vscode".to_string()),
            bugs: Some("https://github.com/prettier/prettier-vscode/issues".to_string()),
            timestamp: Some("2026-03-16T19:14:43Z".to_string()),
            ..Default::default()
        });
        view.readme_md = Some(
            "# Prettier\n\nFormats **JS** and [TypeScript](https://ts.org).\n\n- Zero config\n\n```json\n{\"semi\": false}\n```\n"
                .to_string(),
        );
        view.changelog_md = Some("## 12.4.0\n- Upgraded Prettier engine\n".to_string());
        view.apply_manifest(ExtensionManifest {
            name: "prettier-vscode".to_string(),
            publisher: "esbenp".to_string(),
            version: "12.4.0".to_string(),
            contributes: Some(Contributions {
                commands: Some(vec![ContributedCommand {
                    command: "prettier.forceFormatDocument".to_string(),
                    title: "Format Document (Forced)".to_string(),
                    category: Some("Prettier".to_string()),
                    ..Default::default()
                }]),
                languages: Some(vec![LanguageContribution {
                    id: "javascript".to_string(),
                    extensions: vec![".js".to_string()],
                    ..Default::default()
                }]),
                themes: Some(vec![ThemeContribution {
                    label: "Prettier Dark".to_string(),
                    ui_theme: "vs-dark".to_string(),
                    path: "./theme.json".to_string(),
                }]),
                ..Default::default()
            }),
            ..Default::default()
        });

        let bounds = Rect::from_xywh(0.0, 0.0, 920.0, 640.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // 1. DETAILS tab renders header, verified publisher, comma-formatted downloads, README, sidebar
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Prettier - Code formatter"));
        assert!(scene.contains_text("10,105,196"));
        assert!(scene.contains_text("Install"));
        assert!(scene.contains_text("DETAILS"));
        assert!(scene.contains_text("FEATURES"));
        assert!(scene.contains_text("CHANGELOG"));
        assert!(scene.contains_text("Formats JS and TypeScript."));
        // The identifier is wider than the More Info value column, so it wraps at a separator.
        let runs = scene.glyph_runs();
        let first = runs.iter().position(|r| r.text.starts_with("esbenp.")).unwrap();
        let wrapped = format!("{}{}", runs[first].text, runs[first + 1].text);
        assert_eq!(wrapped, "esbenp.prettier-vscode");
        assert!(runs[first + 1].origin.y > runs[first].origin.y);
        assert!(scene.contains_text("Formatters"));
        assert!(scene.contains_text("Repository"));

        // 2. Click Install button -> emits Install action
        let install_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                DetailClickTarget::Action(ExtensionDetailAction::Install { .. }) => Some(*r),
                _ => None,
            })
            .unwrap();
        let click_center = |r: Rect| {
            Point::new(r.min_x() + r.width() * 0.5, r.min_y() + r.height() * 0.5)
        };
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(click_center(install_rect), MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.take_last_action(),
            Some(ExtensionDetailAction::Install {
                extension_id: "esbenp.prettier-vscode".to_string()
            })
        );

        // 3. Switch to FEATURES tab -> renders commands/languages/themes
        let features_tab = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                DetailClickTarget::Tab(ExtensionDetailTab::Features) => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(click_center(features_tab), MouseButton::Left)),
            bounds,
        );
        assert_eq!(view.active_tab, ExtensionDetailTab::Features);
        let mut feat_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut feat_scene);
        assert!(feat_scene.contains_text("prettier.forceFormatDocument"));
        assert!(feat_scene.contains_text("Prettier Dark"));

        // 4. Switch to CHANGELOG tab
        let changelog_tab = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                DetailClickTarget::Tab(ExtensionDetailTab::Changelog) => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(click_center(changelog_tab), MouseButton::Left)),
            bounds,
        );
        assert_eq!(view.active_tab, ExtensionDetailTab::Changelog);
        let mut chg_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut chg_scene);
        assert!(chg_scene.contains_text("Upgraded Prettier engine"));

        // 5. Installed state shows Disable / Uninstall / Update buttons & scroll clamps safely
        view.installed = true;
        view.enabled = true;
        view.available_update = Some("12.5.0".to_string());
        let mut inst_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut inst_scene);
        assert!(inst_scene.contains_text("Disable"));
        assert!(inst_scene.contains_text("Uninstall"));
        assert!(inst_scene.contains_text("Update to v12.5.0"));

        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(200.0, 300.0), 0.0, f32::NAN)),
            bounds,
        );
        assert!(view.scroll_top.is_finite());
    }

    #[test]
    fn readme_images_from_the_web_open_from_their_alt_text() {
        let mut view = ExtensionDetailView::new(
            "demo.shots",
            "Screenshots Demo",
            "demo",
            "1.0.0",
            "Demo extension",
        );
        view.readme_md =
            Some("# Shots\n\n![Screenshot](https://example.com/images/shot.png)\n".to_string());
        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 720.0);
        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(!scene.contains_text("[Screenshot]"));
        assert!(view.click_targets.read().iter().any(|(_, t)| matches!(
            t,
            DetailClickTarget::Action(ExtensionDetailAction::OpenExternalUrl(url))
                if url == "https://example.com/images/shot.png"
        )));
    }

    #[test]
    fn readme_images_from_the_web_are_drawn_once_downloaded() {
        let mut view = ExtensionDetailView::new(
            "demo.shots",
            "Screenshots Demo",
            "demo",
            "1.0.0",
            "Demo extension",
        );
        view.readme_md =
            Some("# Shots\n\n![Screenshot](https://example.com/images/shot.png)\n".to_string());
        view.changelog_md = Some("![Old](https://example.com/images/old.svg)\n".to_string());
        assert_eq!(
            view.remote_image_urls(),
            &[
                "https://example.com/images/shot.png".to_string(),
                "https://example.com/images/old.svg".to_string(),
            ]
        );
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="#08f"/></svg>"##;
        let image = rustcode_platform::render::decode_remote_image(svg, Some("image/svg+xml")).unwrap();
        assert!(!view.accept_remote_image("https://example.com/other.png", &image));
        assert!(view.accept_remote_image("https://example.com/images/shot.png", &image));
        assert!(!view.accept_remote_image("https://example.com/images/shot.png", &image));

        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 720.0);
        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        // The header icon is a monogram, so the only image is the screenshot.
        assert_eq!(scene.images().len(), 1);
        assert!(!scene.glyph_runs().iter().any(|r| r.text == "Screenshot"));
    }

    #[test]
    fn test_extension_detail_rich_markdown_readme_links_tables_and_strikethrough() {
        let mut view = ExtensionDetailView::new(
            "demo.rich-md",
            "Rich Markdown Demo",
            "demo",
            "1.0.0",
            "Demo extension",
        );
        view.readme_md = Some(
            concat!(
                "# Rich README\n\n",
                "Supports **bold**, *italic*, ~~legacy~~, `inline()`, and [Docs](https://example.com/docs).\n\n",
                "| Feature | Status |\n",
                "| :--- | ---: |\n",
                "| Tables | Ready |\n\n",
                "> Styled blockquote\n\n",
                "```rust\nfn main() {}\n```\n"
            )
            .to_string(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 720.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("bold") && r.bold));
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("italic") && r.italic));
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("legacy") && r.strikethrough));
        assert!(scene.contains_text("Feature"));
        assert!(scene.contains_text("Ready"));
        assert!(scene.contains_text("Styled blockquote"));

        let link_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                DetailClickTarget::Action(ExtensionDetailAction::OpenExternalUrl(url))
                    if url == "https://example.com/docs" =>
                {
                    Some(*r)
                }
                _ => None,
            })
            .expect("README link should register clickable hit target");
        let res = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(link_rect.min_x() + 2.0, link_rect.min_y() + 2.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            view.take_last_action(),
            Some(ExtensionDetailAction::OpenExternalUrl(
                "https://example.com/docs".to_string()
            ))
        );
    }

    #[test]
    fn test_detail_view_svg_icon_version_rollback_and_pack_actions() {
        let mut view = ExtensionDetailView::new(
            "acme.pack-ext",
            "Pack Ext",
            "Acme",
            "2.0.0",
            "Extension pack",
        );
        view.installed = true;
        view.workspace_active = true;
        view.signature_verified = Some(true);
        view.set_available_versions(vec!["2.0.0".into(), "1.4.0".into(), "1.0.0".into()]);
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="orange"/></svg>"#;
        view.set_icon_bytes(svg, Some("image/svg+xml")).unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 1100.0, 720.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert_eq!(scene.images().len(), 1);
        assert!(scene.contains_text("Signature"));
        assert!(scene.contains_text("Verified"));
        assert!(scene.contains_text("Ed25519"));

        let rb_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                DetailClickTarget::ExtendedAction(
                    ExtensionDetailExtendedAction::RollbackVersion { target_version, .. },
                ) if target_version == "1.4.0" => Some(*r),
                _ => None,
            })
            .expect("Rollback button should be rendered");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(rb_rect.min_x() + 4.0, rb_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.take_extended_action(),
            Some(ExtensionDetailExtendedAction::RollbackVersion {
                extension_id: "acme.pack-ext".to_string(),
                target_version: "1.4.0".to_string(),
            })
        );
    }
}
