//! Native GPUI Extension Detail Editor Tab (`Extension: <Display Name>`).
//!
//! Renders an extension overview matching VS Code's extension editor:
//! header (icon badge, display name, publisher + verified checkmark, download count,
//! star rating, description, Install/Disable/Enable/Uninstall/Update/Pre-Release buttons),
//! `DETAILS` / `FEATURES` / `CHANGELOG` sub-tabs, Markdown renderer, and a right-hand
//! metadata sidebar (Identifier, Version, Last Updated, Size, Categories, Resources).

use parking_lot::RwLock;
use rustcode_ext_host::manifest::ExtensionManifest;
use rustcode_ext_host::marketplace::ExtensionMetadata;
use rustcode_platform::render::{
    push_label_glyph_runs, CursorShape, Edges, EventResult, FontMetrics, GlyphRun, InputEvent,
    MouseButton, Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};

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

#[derive(Debug, Clone, PartialEq, Eq)]
enum DetailClickTarget {
    Tab(ExtensionDetailTab),
    Action(ExtensionDetailAction),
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

    fn render_markdown_body(
        &self,
        markdown: &str,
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
        let blocks = parse_markdown_blocks(markdown);
        let body_size = font.font_size;
        let line_h = (font.line_height * 1.18).max(18.0);

        for block in blocks {
            match block {
                MdBlock::Heading { level, text } => {
                    let (scale, extra_top, divider) = match level {
                        1 => (1.55, 8.0, true),
                        2 => (1.28, 12.0, true),
                        _ => (1.1, 8.0, false),
                    };
                    y += extra_top;
                    let sz = (font.font_size * scale).max(1.0);
                    let h_line = (font.line_height * scale * 1.1).max(20.0);
                    for wrapped in wrap_text_lines(&text, col_w, font, sz) {
                        if y + h_line > clip_rect.min_y() && y < clip_rect.max_y() {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    wrapped,
                                    Point::new(start_x, y),
                                    Rect::from_xywh(start_x, y, col_w, h_line),
                                    theme.editor_foreground,
                                    sz,
                                )
                                .with_font_metrics(font)
                                .with_style(true, false, false),
                            );
                        }
                        y += h_line;
                    }
                    if divider {
                        y += 4.0;
                        if y + 1.0 > clip_rect.min_y() && y < clip_rect.max_y() {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(start_x, y, col_w, 1.0))
                                    .with_background(theme.panel_border),
                            );
                        }
                        y += 8.0;
                    } else {
                        y += 4.0;
                    }
                }
                MdBlock::Paragraph(text) => {
                    for wrapped in wrap_text_lines(&text, col_w, font, body_size) {
                        if y + line_h > clip_rect.min_y() && y < clip_rect.max_y() {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    wrapped,
                                    Point::new(start_x, y),
                                    Rect::from_xywh(start_x, y, col_w, line_h),
                                    theme.editor_foreground,
                                    body_size,
                                )
                                .with_font_metrics(font),
                            );
                        }
                        y += line_h;
                    }
                    y += 8.0;
                }
                MdBlock::ListItem(text) => {
                    let indent = 16.0;
                    let item_w = (col_w - indent).max(60.0);
                    let wrapped = wrap_text_lines(&text, item_w, font, body_size);
                    for (idx, line) in wrapped.into_iter().enumerate() {
                        if y + line_h > clip_rect.min_y() && y < clip_rect.max_y() {
                            if idx == 0 {
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        "•".to_string(),
                                        Point::new(start_x + 4.0, y),
                                        Rect::from_xywh(start_x + 4.0, y, 12.0, line_h),
                                        theme.chrome.link_fg,
                                        body_size,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                            scene.push_finite_text(
                                GlyphRun::new(
                                    line,
                                    Point::new(start_x + indent, y),
                                    Rect::from_xywh(start_x + indent, y, item_w, line_h),
                                    theme.editor_foreground,
                                    body_size,
                                )
                                .with_font_metrics(font),
                            );
                        }
                        y += line_h;
                    }
                    y += 2.0;
                }
                MdBlock::Blockquote(text) => {
                    let indent = 14.0;
                    let q_w = (col_w - indent).max(60.0);
                    let wrapped = wrap_text_lines(&text, q_w, font, body_size);
                    let block_h = (wrapped.len() as f32 * line_h).max(line_h);
                    if y + block_h > clip_rect.min_y() && y < clip_rect.max_y() {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(start_x, y, 3.0, block_h))
                                .with_background(theme.activity_bar_active_border),
                        );
                    }
                    for line in wrapped {
                        if y + line_h > clip_rect.min_y() && y < clip_rect.max_y() {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    line,
                                    Point::new(start_x + indent, y),
                                    Rect::from_xywh(start_x + indent, y, q_w, line_h),
                                    theme.chrome.description_fg,
                                    body_size,
                                )
                                .with_font_metrics(font)
                                .with_style(false, true, false),
                            );
                        }
                        y += line_h;
                    }
                    y += 8.0;
                }
                MdBlock::CodeBlock(lines) => {
                    let code_size = (font.font_size * 0.88).max(1.0);
                    let code_line_h = (font.line_height * 1.05).max(16.0);
                    let pad = 10.0;
                    let block_h = (lines.len().max(1) as f32 * code_line_h + pad * 2.0).max(32.0);
                    if y + block_h > clip_rect.min_y() && y < clip_rect.max_y() {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(start_x, y, col_w, block_h))
                                .with_background(theme.panel_bg)
                                .with_border(theme.panel_border, 1.0)
                                .with_corner_radius(4.0),
                        );
                        for (idx, line) in lines.iter().enumerate() {
                            let ly = y + pad + idx as f32 * code_line_h;
                            if ly + code_line_h > clip_rect.min_y() && ly < clip_rect.max_y() {
                                let clipped = font.truncate_text_to_width(
                                    line,
                                    (col_w - pad * 2.0).max(20.0),
                                    code_size,
                                );
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        clipped,
                                        Point::new(start_x + pad, ly),
                                        Rect::from_xywh(
                                            start_x + pad,
                                            ly,
                                            (col_w - pad * 2.0).max(20.0),
                                            code_line_h,
                                        ),
                                        theme.editor_foreground,
                                        code_size,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                        }
                    }
                    y += block_h + 10.0;
                }
                MdBlock::HorizontalRule => {
                    y += 6.0;
                    if y + 1.0 > clip_rect.min_y() && y < clip_rect.max_y() {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(start_x, y, col_w, 1.0))
                                .with_background(theme.panel_border),
                        );
                    }
                    y += 10.0;
                }
            }
        }
        y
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
            if self.enabled {
                "Installed"
            } else {
                "Disabled"
            }
        } else {
            "Not Installed"
        };
        draw_kv("Status", status_val, &mut y, scene);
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
        let title_txt = font.truncate_text_to_width(&self.display_name, title_max_w, title_sz);
        let title_drawn_w = font.text_width_sized(&title_txt, title_sz);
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
                    .with_background(theme.activity_bar_active_border),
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
        let end_y = match self.active_tab {
            ExtensionDetailTab::Details => {
                if let Some(md) = self.readme_md.as_deref().filter(|s| !s.trim().is_empty()) {
                    self.render_markdown_body(md, content_origin, content_w, &body_ctx, scene)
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
                    content_start_y + font.line_height + 24.0
                } else {
                    let fallback = format!(
                        "# {}\n\n{}\n\nIdentifier: `{}`",
                        self.display_name, self.description, self.extension_id
                    );
                    self.render_markdown_body(&fallback, content_origin, content_w, &body_ctx, scene)
                }
            }
            ExtensionDetailTab::Features => {
                self.render_features_body(content_origin, content_w, &body_ctx, scene)
            }
            ExtensionDetailTab::Changelog => {
                if let Some(md) = self.changelog_md.as_deref().filter(|s| !s.trim().is_empty()) {
                    self.render_markdown_body(md, content_origin, content_w, &body_ctx, scene)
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
                    content_start_y + font.line_height + 24.0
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
                    content_start_y + font.line_height + 24.0
                }
            }
        };

        let total_content_h = ((end_y - content_start_y) + 36.0).max(0.0);
        *self.last_content_height.write() = total_content_h;
        *self.last_body_height.write() = body_h;
        theme.push_scrollbar(scene, main_rect, total_content_h, safe_scroll);
        scene.pop_clip();

        if show_sidebar {
            let sidebar_rect = Rect::from_xywh(main_rect.max_x(), body_y, sidebar_w, body_h);
            self.render_sidebar(sidebar_rect, theme, font, scene, &mut targets);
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
                    Some(DetailClickTarget::Tab(tab)) => {
                        if self.active_tab != tab {
                            self.active_tab = tab;
                            self.scroll_top = 0.0;
                        }
                        EventResult::Consumed
                    }
                    Some(DetailClickTarget::Action(action)) => {
                        self.last_action = Some(action);
                        EventResult::Consumed
                    }
                    None => EventResult::Consumed,
                }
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

#[derive(Debug, Clone)]
enum MdBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    ListItem(String),
    Blockquote(String),
    CodeBlock(Vec<String>),
    HorizontalRule,
}

fn clean_inline_markdown(raw: &str) -> String {
    // Strip HTML tags like <img ...>, <a ...>, </a>, <br>, etc.
    let mut no_html = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            no_html.push(ch);
        }
    }

    // Simplify markdown images `![alt](url)` and links `[label](url)` -> `label`
    let mut out = String::with_capacity(no_html.len());
    let bytes = no_html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_img = bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[';
        if is_img || bytes[i] == b'[' {
            let bracket_start = if is_img { i + 1 } else { i };
            if let Some(close_br) = no_html[bracket_start + 1..].find(']') {
                let abs_close = bracket_start + 1 + close_br;
                if bytes.get(abs_close + 1) == Some(&b'(') {
                    if let Some(close_paren) = no_html[abs_close + 2..].find(')') {
                        let label = &no_html[bracket_start + 1..abs_close];
                        if !is_img || (!label.trim().is_empty() && !label.contains("http")) {
                            out.push_str(label);
                        }
                        i = abs_close + 2 + close_paren + 1;
                        continue;
                    }
                }
            }
        }
        let ch = no_html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    // Remove emphasis markers (`**`, `__`, `` ` ``) cleanly
    let cleaned = out
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_markdown_blocks(markdown: &str) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut in_code = false;
    let mut code_lines: Vec<String> = Vec::new();
    let mut para_buf: Vec<String> = Vec::new();

    let flush_para = |buf: &mut Vec<String>, out: &mut Vec<MdBlock>| {
        if !buf.is_empty() {
            let joined = clean_inline_markdown(&buf.join(" "));
            buf.clear();
            if !joined.is_empty() {
                out.push(MdBlock::Paragraph(joined));
            }
        }
    };

    for raw_line in markdown.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            flush_para(&mut para_buf, &mut blocks);
            if in_code {
                blocks.push(MdBlock::CodeBlock(std::mem::take(&mut code_lines)));
                in_code = false;
            } else {
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_lines.push(line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut blocks);
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MdBlock::HorizontalRule);
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("### ") {
            flush_para(&mut para_buf, &mut blocks);
            let txt = clean_inline_markdown(rest);
            if !txt.is_empty() {
                blocks.push(MdBlock::Heading { level: 3, text: txt });
            }
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            flush_para(&mut para_buf, &mut blocks);
            let txt = clean_inline_markdown(rest);
            if !txt.is_empty() {
                blocks.push(MdBlock::Heading { level: 2, text: txt });
            }
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            flush_para(&mut para_buf, &mut blocks);
            let txt = clean_inline_markdown(rest);
            if !txt.is_empty() {
                blocks.push(MdBlock::Heading { level: 1, text: txt });
            }
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            flush_para(&mut para_buf, &mut blocks);
            let txt = clean_inline_markdown(rest);
            if !txt.is_empty() {
                blocks.push(MdBlock::Blockquote(txt));
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            flush_para(&mut para_buf, &mut blocks);
            let txt = clean_inline_markdown(rest);
            if !txt.is_empty() {
                blocks.push(MdBlock::ListItem(txt));
            }
        } else if let Some(rest) = strip_ordered_list_prefix(trimmed) {
            flush_para(&mut para_buf, &mut blocks);
            let txt = clean_inline_markdown(rest);
            if !txt.is_empty() {
                blocks.push(MdBlock::ListItem(txt));
            }
        } else if trimmed.starts_with("<img ")
            || trimmed.starts_with("<!--")
            || (trimmed.starts_with('<') && trimmed.ends_with('>') && clean_inline_markdown(trimmed).is_empty())
        {
            // Skip pure HTML badge/comment lines cleanly
            continue;
        } else {
            para_buf.push(trimmed.to_string());
        }
    }

    if in_code && !code_lines.is_empty() {
        blocks.push(MdBlock::CodeBlock(code_lines));
    }
    flush_para(&mut para_buf, &mut blocks);
    blocks
}

fn strip_ordered_list_prefix(s: &str) -> Option<&str> {
    let dot = s.find(". ")?;
    if dot > 0 && dot <= 3 && s[..dot].bytes().all(|b| b.is_ascii_digit()) {
        Some(&s[dot + 2..])
    } else {
        None
    }
}

fn wrap_text_lines(text: &str, max_width: f32, font: &FontMetrics, font_size: f32) -> Vec<String> {
    if text.is_empty() || !max_width.is_finite() || max_width <= 20.0 {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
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
        assert!(scene.contains_text("esbenp.prettier-vscode"));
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
}
