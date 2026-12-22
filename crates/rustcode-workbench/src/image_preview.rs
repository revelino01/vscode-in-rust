//! Read-only image preview editor, like VS Code's built-in image viewer.
//!
//! Opening a picture used to show an empty text editor (hand-test notes C1 and F1). PNG files
//! are decoded and drawn centred, scaled down to fit; other image formats get a short page
//! that names the file instead of a text or hex view.

use rustcode_platform::render::{
    decode_png_bytes, FontMetrics, GlyphRun, ImageData, ImageQuad, Point, Quad, Rect, Scene,
    WorkbenchThemeStyles,
};
use std::path::{Path, PathBuf};

/// Largest image file the preview will read (VS Code opens far larger, but the decoded
/// RGBA buffer has to fit in memory comfortably).
pub const MAX_IMAGE_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "gif", "webp", "bmp", "ico", "tif", "tiff", "avif", "svg",
];

/// Whether `path` names a picture that should open in the image preview, not as text.
///
/// SVG is text, so like VS Code it still opens as text; it is listed here only so that
/// [`ImagePreview`] can name it.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|e| e != "svg" && IMAGE_EXTENSIONS.contains(&e.as_str()))
}

#[derive(Debug, Clone)]
pub struct ImagePreview {
    pub title: String,
    pub path: PathBuf,
    pub file_size: u64,
    /// The decoded picture, or why it can't be shown.
    pub image: Result<ImageData, String>,
}

impl ImagePreview {
    pub fn load(path: &Path, title: &str) -> Self {
        let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let image = if file_size > MAX_IMAGE_PREVIEW_BYTES {
            Err("The image is too large to show.".to_string())
        } else if ext == "png" {
            std::fs::read(path)
                .map_err(|e| format!("The image could not be read: {e}"))
                .and_then(|bytes| {
                    decode_png_bytes(&bytes)
                        .map_err(|e| format!("The image could not be decoded: {e}"))
                })
        } else {
            Err(format!(
                "RustCode can't show {} images yet.",
                ext.to_ascii_uppercase()
            ))
        };
        Self {
            title: title.to_string(),
            path: path.to_path_buf(),
            file_size,
            image,
        }
    }

    /// Status text under the picture, e.g. `640 × 480, 12.3 KB`.
    pub fn caption(&self) -> String {
        let size = format_size(self.file_size);
        match &self.image {
            Ok(img) => format!("{} \u{d7} {}, {size}", img.width, img.height),
            Err(_) => size,
        }
    }

    /// Where the picture is drawn: its natural size, scaled down to fit and centred.
    pub fn image_rect(&self, rect: Rect) -> Option<Rect> {
        let img = self.image.as_ref().ok()?;
        if img.width == 0 || img.height == 0 {
            return None;
        }
        let margin = 16.0;
        let caption_h = 28.0;
        let avail_w = (rect.width() - 2.0 * margin).max(1.0);
        let avail_h = (rect.height() - 2.0 * margin - caption_h).max(1.0);
        let (w, h) = (img.width as f32, img.height as f32);
        let scale = (avail_w / w).min(avail_h / h).min(1.0);
        let (dw, dh) = ((w * scale).max(1.0), (h * scale).max(1.0));
        let x = rect.min_x() + (rect.width() - dw) / 2.0;
        let y = rect.min_y() + margin + (avail_h - dh) / 2.0;
        Some(Rect::from_xywh(x, y, dw, dh))
    }

    pub fn render(
        &self,
        rect: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        scene.push_finite_quad(Quad::new(rect).with_background(theme.editor_background));
        let text_x = rect.min_x() + 16.0;
        let text_w = (rect.width() - 32.0).max(0.0);
        match &self.image {
            Ok(img) => {
                if let Some(r) = self.image_rect(rect) {
                    scene.push_finite_image(ImageQuad::new(r, img.clone()));
                    let y = r.max_y() + 8.0;
                    scene.push_finite_text(
                        GlyphRun::new(
                            self.caption(),
                            Point::new(text_x, y),
                            Rect::from_xywh(text_x, y, text_w, font.line_height),
                            theme.tab_inactive_fg,
                            font.font_size * 0.9,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
            Err(reason) => {
                let y = rect.min_y() + 24.0;
                for (i, line) in [
                    format!("{} ({})", self.title, self.caption()),
                    reason.clone(),
                ]
                .into_iter()
                .enumerate()
                {
                    let ly = y + i as f32 * (font.line_height + 6.0);
                    scene.push_finite_text(
                        GlyphRun::new(
                            line,
                            Point::new(text_x, ly),
                            Rect::from_xywh(text_x, ly, text_w, font.line_height),
                            if i == 0 {
                                theme.editor_foreground
                            } else {
                                theme.tab_inactive_fg
                            },
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
        }
    }
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{:.1} MB", b / (KB * KB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer
                .write_image_data(&vec![200u8; (w * h * 4) as usize])
                .unwrap();
        }
        out
    }

    /// Hand-test note F1: a PNG opens as a picture, not an empty text editor.
    #[test]
    fn png_decodes_scales_to_fit_and_other_formats_explain() {
        let dir = tempfile::tempdir().unwrap();
        let png_path = dir.path().join("pic.png");
        std::fs::write(&png_path, tiny_png(400, 200)).unwrap();
        assert!(is_image_path(&png_path));
        assert!(!is_image_path(Path::new("logo.svg")));
        assert!(!is_image_path(Path::new("main.rs")));

        let preview = ImagePreview::load(&png_path, "pic.png");
        let img = preview.image.as_ref().unwrap();
        assert_eq!((img.width, img.height), (400, 200));
        assert!(preview.caption().starts_with("400 \u{d7} 200"));
        let fit = preview
            .image_rect(Rect::from_xywh(0.0, 0.0, 232.0, 400.0))
            .unwrap();
        assert!((fit.width() - 200.0).abs() < 0.5 && (fit.height() - 100.0).abs() < 0.5);

        let jpg = dir.path().join("photo.jpg");
        std::fs::write(&jpg, [0xFF, 0xD8, 0xFF, 0x00]).unwrap();
        let p = ImagePreview::load(&jpg, "photo.jpg");
        assert!(p.image.unwrap_err().contains("JPG"));

        let mut scene = Scene::new();
        preview.render(
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
            &WorkbenchThemeStyles::default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(scene
            .nodes()
            .iter()
            .any(|n| matches!(n, rustcode_platform::render::SceneNode::Image(_))));
    }
}
