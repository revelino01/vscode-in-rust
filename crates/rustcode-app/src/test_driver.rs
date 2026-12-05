//! Script format of `rustcode --test-driver <SCRIPT.json>`: a JSON array of steps that the
//! desktop loop feeds through the same input handling as OS events, followed by a report.

use rustcode_platform::keybindings::KeyCombo;
use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default fraction of pixels allowed to differ from a golden baseline PNG (0.1%).
pub const DEFAULT_GOLDEN_MAX_DIFF: f64 = 0.001;

/// Live GPU presentation frame budget corresponding to 120 FPS (1000 / 120 ms).
pub const STRICT_GPU_FRAME_BUDGET_MS: f64 = 8.33;

fn default_golden_max_diff() -> f64 {
    DEFAULT_GOLDEN_MAX_DIFF
}

/// One step, written as a single-key object such as `{"key": "ctrl+p"}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverStep {
    /// A key chord in `keybindings.json` syntax.
    Key(String),
    /// Characters typed one by one.
    Text(String),
    /// Left click at logical window coordinates.
    Click { x: f32, y: f32 },
    Move { x: f32, y: f32 },
    /// Wheel movement `dy` with the pointer at `x`, `y`.
    Scroll { x: f32, y: f32, dy: f32 },
    /// A command id.
    Command(String),
    /// Open a file, relative to the working directory.
    Open(String),
    /// Drop a file or folder on the window.
    Drop(String),
    WaitFrames(u32),
    AssertTitleContains(String),
    AssertDecorated(bool),
    AssertActiveEditor(String),
    /// Largest difference in logical pixels between the layout width of the cursor line and
    /// the advance of the glyphs the renderer shapes for it.
    AssertCaretMatchesGlyphs(f32),
    /// Stay idle for `ms` and allow at most `max` redraws (caret blink included).
    AssertIdleRedraws { ms: u64, max: u32 },
    /// Slowest frame since the previous check, in milliseconds.
    AssertMaxFrameMs(f64),
    /// Save a PNG next to the report.
    Screenshot(String),
    /// Capture the live window scene and compare against `tests/goldens/<os>/<name>.png`.
    AssertGolden {
        name: String,
        #[serde(default = "default_golden_max_diff")]
        max_diff_fraction: f64,
    },
    /// Ask for a window of this logical size.
    Resize { width: f32, height: f32 },
    AssertWindowSize { width: f32, height: f32 },
    AssertFullScreen(bool),
    /// Move the window; physical screen coordinates.
    MoveWindow { x: i32, y: i32 },
    AssertWindowPosition { x: i32, y: i32 },
}

#[derive(Debug, Clone, Serialize)]
pub struct StepResult {
    pub index: usize,
    pub step: DriverStep,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DriverReport {
    pub passed: bool,
    pub redraws: u64,
    pub steps: Vec<StepResult>,
}

impl DriverReport {
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, text).map_err(|e| format!("Cannot write {}: {e}", path.display()))
    }
}

/// Where the report of `script` goes: `name.json` -> `name.report.json`.
pub fn report_path(script: &Path) -> PathBuf {
    script.with_extension("report.json")
}

pub fn parse_script(text: &str) -> Result<Vec<DriverStep>, String> {
    serde_json::from_str(text).map_err(|e| format!("Invalid test driver script: {e}"))
}

/// The key-down event for a chord such as `ctrl+shift+p`.
pub fn key_event(chord: &str) -> Result<InputEvent, String> {
    let combo = KeyCombo::parse(chord).ok_or_else(|| format!("Invalid key '{chord}'"))?;
    let key = match combo.key.as_str() {
        "enter" => KeyCode::Enter,
        "escape" => KeyCode::Escape,
        "backspace" => KeyCode::Backspace,
        "tab" => KeyCode::Tab,
        "space" => KeyCode::Space,
        "delete" => KeyCode::Delete,
        "up" => KeyCode::ArrowUp,
        "down" => KeyCode::ArrowDown,
        "left" => KeyCode::ArrowLeft,
        "right" => KeyCode::ArrowRight,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "f1" => KeyCode::F1,
        "f2" => KeyCode::F2,
        "f3" => KeyCode::F3,
        "f4" => KeyCode::F4,
        "f5" => KeyCode::F5,
        "f6" => KeyCode::F6,
        "f7" => KeyCode::F7,
        "f8" => KeyCode::F8,
        "f9" => KeyCode::F9,
        "f10" => KeyCode::F10,
        "f11" => KeyCode::F11,
        "f12" => KeyCode::F12,
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => KeyCode::Char(c),
                _ => return Err(format!("Unknown key '{chord}'")),
            }
        }
    };
    Ok(InputEvent::KeyDown(KeyEvent::new(key, combo.modifiers)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;

    #[test]
    fn test_parse_script_and_key_chords() {
        let steps = parse_script(
            r#"[{"key":"ctrl+p"},{"wait_frames":2},{"assert_idle_redraws":{"ms":500,"max":3}}]"#,
        )
        .unwrap();
        assert_eq!(steps[0], DriverStep::Key("ctrl+p".to_string()));
        assert_eq!(steps[2], DriverStep::AssertIdleRedraws { ms: 500, max: 3 });
        assert!(parse_script(r#"[{"nope":1}]"#).is_err());

        let InputEvent::KeyDown(event) = key_event("ctrl+p").unwrap() else {
            panic!("expected a key press");
        };
        assert_eq!(event.key, KeyCode::Char('p'));
        assert_eq!(
            event.modifiers,
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            }
        );
        assert!(key_event("ctrl+nothing").is_err());
        assert_eq!(report_path(Path::new("a/b.json")), PathBuf::from("a/b.report.json"));
    }

    #[test]
    fn test_parse_assert_golden_default_and_custom_threshold() {
        assert!((DEFAULT_GOLDEN_MAX_DIFF - 0.001).abs() < 1e-12);
        assert!((STRICT_GPU_FRAME_BUDGET_MS - 8.33).abs() < 1e-12);
        let steps = parse_script(
            r#"[
                {"assert_golden": {"name": "editor"}},
                {"assert_golden": {"name": "unicode", "max_diff_fraction": 0.0005}}
            ]"#,
        )
        .unwrap();
        assert_eq!(
            steps[0],
            DriverStep::AssertGolden {
                name: "editor".to_string(),
                max_diff_fraction: DEFAULT_GOLDEN_MAX_DIFF,
            }
        );
        assert_eq!(
            steps[1],
            DriverStep::AssertGolden {
                name: "unicode".to_string(),
                max_diff_fraction: 0.0005,
            }
        );
    }
}
