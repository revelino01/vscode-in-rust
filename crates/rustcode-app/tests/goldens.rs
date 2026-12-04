//! Golden screenshots of workbench states rendered with `WgpuRenderSurface::new_headless`.
//!
//! References live in `tests/goldens/<os>/<name>.png` at the repository root. A missing
//! reference is recorded to `<target>/golden-actual/<os>/` and the test passes, so CI can
//! upload candidates for review. Skips when the machine has no usable GPU adapter.

use rustcode_app::RustCodeContext;
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::render::{desktop_text_measurer, read_png_rgba, WgpuRenderSurface};
use serde_json::json;
use std::path::PathBuf;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;
/// Largest per-channel difference that still counts as the same pixel.
const CHANNEL_TOLERANCE: u8 = 24;
/// Fraction of pixels allowed to differ (anti-aliasing and font hinting).
const MAX_DIFF_FRACTION: f64 = 0.01;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn actual_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"))
        .join("golden-actual")
        .join(std::env::consts::OS)
}

fn render_state(theme: &str, command: Option<&str>) -> Option<WgpuRenderSurface> {
    let mut surface = match WgpuRenderSurface::new_headless(WIDTH, HEIGHT, 1.0) {
        Ok(surface) => surface,
        Err(err) => {
            eprintln!("skipping golden screenshots: {err}");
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
        "file:///golden/main.rs",
        "main.rs",
        "// Golden sample\nfn main() {\n    println!(\"hello\");\n}\n",
        false,
    );
    if let Some(command) = command {
        window.handle_builtin_command_effects(command);
    }
    let _ = window.render(&mut surface);
    Some(surface)
}

fn check_golden(name: &str, theme: &str, command: Option<&str>) {
    let Some(surface) = render_state(theme, command) else {
        return;
    };
    let actual = surface.read_rgba().expect("read back frame");
    let file = format!("{name}.png");
    let golden = repo_root()
        .join("tests")
        .join("goldens")
        .join(std::env::consts::OS)
        .join(&file);
    let out_dir = actual_dir();
    std::fs::create_dir_all(&out_dir).expect("create output directory");

    if !golden.is_file() {
        surface.save_png(&out_dir.join(&file)).expect("record golden");
        eprintln!("no golden for {name}; recorded {}", out_dir.join(&file).display());
        return;
    }

    let (width, height, expected) = read_png_rgba(&golden).expect("read golden");
    assert_eq!((width, height), (WIDTH, HEIGHT), "golden {name} has another size");
    let differing = actual
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.as_chunks::<4>().0.iter())
        .filter(|(a, e)| {
            a.iter()
                .zip(e.iter())
                .any(|(x, y)| x.abs_diff(*y) > CHANNEL_TOLERANCE)
        })
        .count();
    let fraction = differing as f64 / f64::from(WIDTH * HEIGHT);
    if fraction > MAX_DIFF_FRACTION {
        surface.save_png(&out_dir.join(&file)).expect("record mismatch");
        panic!("{name}: {:.2}% of pixels differ from the golden", fraction * 100.0);
    }
}

#[test]
fn golden_editor_themes() {
    check_golden("editor-dark-modern", "Default Dark Modern", None);
    check_golden("editor-light-modern", "Default Light Modern", None);
    check_golden("editor-high-contrast", "Default High Contrast", None);
}

#[test]
fn golden_command_palette_and_settings() {
    check_golden(
        "command-palette-dark-modern",
        "Default Dark Modern",
        Some("workbench.action.showCommands"),
    );
    check_golden(
        "settings-light-modern",
        "Default Light Modern",
        Some("workbench.action.openSettings"),
    );
}
