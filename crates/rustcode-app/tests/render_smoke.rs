//! Fast headless WGPU render smoke checks.
//!
//! Renders core workbench themes and overlays through `WgpuRenderSurface::new_headless`,
//! verifying non-flat RGBA output, rendered quads/glyphs, and visible visual differences without
//! writing any files to disk. Gracefully skips on machines without a usable GPU adapter.

use rustcode_app::RustCodeContext;
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::render::{
    desktop_text_measurer, diff_rgba, WgpuRenderSurface, DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
};
use serde_json::json;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;

/// Serialize headless WGPU tests within this test binary so Mesa's software EGL/DRI3
/// backend on headless Linux runners is never initialized or torn down concurrently.
static HEADLESS_GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_headless_gpu() -> std::sync::MutexGuard<'static, ()> {
    HEADLESS_GPU_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn render_state(theme: &str, command: Option<&str>) -> Option<WgpuRenderSurface> {
    let mut surface = match WgpuRenderSurface::new_headless(WIDTH, HEIGHT, 1.0) {
        Ok(surface) => surface,
        Err(err) => {
            eprintln!("skipping headless render smoke tests: {err}");
            return None;
        }
    };
    let context = RustCodeContext::new();
    let mut window = context.create_window();
    window.set_text_measurer(desktop_text_measurer());
    window
        .config
        .update("workbench.colorTheme", json!(theme), ConfigurationTarget::User)
        .expect("set theme");
    window.sync_configuration();
    window.open_file(
        "file:///smoke/main.rs",
        "main.rs",
        "// Render smoke sample\nfn main() {\n    println!(\"hello\");\n}\n",
        false,
    );
    if let Some(command) = command {
        window.handle_builtin_command_effects(command);
    }
    let _ = window.render(&mut surface);
    Some(surface)
}

fn assert_non_flat_render(name: &str, theme: &str, command: Option<&str>) -> Option<Vec<u8>> {
    let surface = render_state(theme, command)?;
    let stats = surface.last_frame_stats();
    assert!(stats.draw_calls > 0, "{name}: expected draw_calls > 0");
    assert!(stats.quad_count > 0, "{name}: expected quad_count > 0");
    assert!(stats.glyph_count > 0, "{name}: expected glyph_count > 0");

    let rgba = surface.read_rgba().expect("read back headless frame");
    let expected_bytes = (WIDTH as usize) * (HEIGHT as usize) * 4;
    assert_eq!(
        rgba.len(),
        expected_bytes,
        "{name}: unexpected RGBA byte length"
    );

    let first = &rgba[..4];
    assert!(
        rgba.as_chunks::<4>().0.iter().any(|px| px.as_slice() != first),
        "{name}: rendered frame is a single flat colour"
    );
    assert!(
        rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
        "{name}: rendered frame is completely transparent"
    );
    Some(rgba)
}

#[test]
fn render_smoke_editor_themes() {
    let _gpu_guard = lock_headless_gpu();
    let dark = assert_non_flat_render("editor-dark-modern", "Default Dark Modern", None);
    let light = assert_non_flat_render("editor-light-modern", "Default Light Modern", None);
    let hc = assert_non_flat_render("editor-high-contrast", "Default High Contrast", None);

    if let (Some(dark), Some(light), Some(hc)) = (dark, light, hc) {
        let dark_vs_light = diff_rgba(
            &dark,
            &light,
            WIDTH,
            HEIGHT,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
        )
        .expect("diff dark vs light");
        assert!(
            dark_vs_light > 0.0,
            "Dark Modern and Light Modern should render visibly different frames"
        );
        let dark_vs_hc = diff_rgba(
            &dark,
            &hc,
            WIDTH,
            HEIGHT,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
        )
        .expect("diff dark vs high contrast");
        assert!(
            dark_vs_hc > 0.0,
            "Dark Modern and High Contrast should render visibly different frames"
        );
    }
}

#[test]
fn render_smoke_command_palette_and_settings() {
    let _gpu_guard = lock_headless_gpu();
    let palette = assert_non_flat_render(
        "command-palette-dark-modern",
        "Default Dark Modern",
        Some("workbench.action.showCommands"),
    );
    let settings = assert_non_flat_render(
        "settings-light-modern",
        "Default Light Modern",
        Some("workbench.action.openSettings"),
    );

    if let (Some(palette), Some(settings)) = (palette, settings) {
        let diff = diff_rgba(
            &palette,
            &settings,
            WIDTH,
            HEIGHT,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
        )
        .expect("diff command palette vs settings");
        assert!(
            diff > 0.0,
            "Command Palette and Settings should render visibly different frames"
        );
    }
}
