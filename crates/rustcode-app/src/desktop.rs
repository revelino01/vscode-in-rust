//! Native desktop window & `winit` OS event loop (`#[cfg(feature = "desktop")]`).

use crate::cli::CliOptions;
use crate::test_driver::{
    key_event, parse_script, report_path, DriverReport, DriverStep, StepResult,
};
use crate::multi_window::{
    OpenRequest, SingleInstanceBind, SingleInstanceIpc, SingleInstanceIpcServer, WindowManager,
    WindowRouteDecision,
};
use crate::runtime::{
    apply_open_request, bootstrap_app, finalize_window_hot_exit, save_workbench_state,
    workspace_storage_key, BootstrappedApp, RuntimeLoop,
};
use crate::RustCodeContext;
use parking_lot::Mutex;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use rustcode_platform::accessibility::AccessKitBridge;
use rustcode_platform::backups::BackupService;
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::os_ux::{AppPaths, ClipboardBackend, FileDialogBackend};
use rustcode_platform::render::{
    sanitize_scale_factor, ClickTracker, CursorShape, GlyphRun, InputEvent, KeyCode, KeyEvent,
    MouseButton, Rgba,
    MouseEvent, MouseMoveEvent, Point, Rect, RenderSurface, Scene, ScrollEvent, Size,
    WgpuRenderSurface,
};
use rustcode_platform::trust::WorkspaceTrustService;
use rustcode_platform::storage::{
    load_window_state, sanitize_window_state, save_window_state, PersistedWindowState,
    StorageBackend, WindowRestoreMode,
};
use rustcode_workbench::titlebar::TitleBarStyle;
use rustcode_workbench::WorkbenchWindow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, MouseButton as WinitMouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode as WinitPhysicalKeyCode, ModifiersState, NamedKey, PhysicalKey};
#[cfg(target_os = "macos")]
use winit::platform::macos::{WindowAttributesExtMacOS, WindowExtMacOS};
use winit::window::{
    CursorIcon, Fullscreen, ResizeDirection, Theme, Window, WindowAttributes, WindowId,
};

#[derive(Debug)]
pub enum DesktopWakeEvent {
    RuntimeTick,
    IpcOpenRequest,
    AccessKit(accesskit_winit::Event),
    /// A command chosen in the native application menu.
    MenuCommand(String),
}

impl From<accesskit_winit::Event> for DesktopWakeEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

/// Translate `winit::keyboard::ModifiersState` into RustCode `Modifiers`.
pub fn translate_winit_modifiers(state: ModifiersState) -> Modifiers {
    Modifiers {
        ctrl: state.control_key(),
        shift: state.shift_key(),
        alt: state.alt_key(),
        meta: state.super_key(),
    }
}

/// Logical border hit-test width (px) for frameless (`titleBarStyle = "custom"`) window resizing.
pub const RESIZE_BORDER_PX: f32 = 6.0;
const CARET_BLINK_INTERVAL: Duration = Duration::from_millis(530);

/// Hit-tests `pos` against the outer resize borders of a frameless window.
pub fn hit_test_resize_border(
    pos: Point,
    bounds: Rect,
    border_px: f32,
) -> Option<ResizeDirection> {
    if !bounds.is_finite_positive()
        || !pos.x.is_finite()
        || !pos.y.is_finite()
        || !bounds.contains(pos)
    {
        return None;
    }
    let b = border_px
        .max(1.0)
        .min(bounds.width() * 0.25)
        .min(bounds.height() * 0.25);
    let left = pos.x - bounds.min_x() <= b;
    let right = bounds.max_x() - pos.x <= b;
    let top = pos.y - bounds.min_y() <= b;
    let bottom = bounds.max_y() - pos.y <= b;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeDirection::NorthWest),
        (_, true, true, _) => Some(ResizeDirection::NorthEast),
        (true, _, _, true) => Some(ResizeDirection::SouthWest),
        (_, true, _, true) => Some(ResizeDirection::SouthEast),
        (true, _, _, _) => Some(ResizeDirection::West),
        (_, true, _, _) => Some(ResizeDirection::East),
        (_, _, true, _) => Some(ResizeDirection::North),
        (_, _, _, true) => Some(ResizeDirection::South),
        _ => None,
    }
}

/// Maps a platform-independent `CursorShape` to `winit::window::CursorIcon`.
pub fn cursor_shape_to_winit(shape: CursorShape) -> CursorIcon {
    match shape {
        CursorShape::Default => CursorIcon::Default,
        CursorShape::Text => CursorIcon::Text,
        CursorShape::Pointer => CursorIcon::Pointer,
        CursorShape::ColResize => CursorIcon::ColResize,
        CursorShape::RowResize => CursorIcon::RowResize,
        CursorShape::Grab => CursorIcon::Grab,
        CursorShape::Grabbing => CursorIcon::Grabbing,
        CursorShape::NwResize => CursorIcon::NwResize,
        CursorShape::NeResize => CursorIcon::NeResize,
        CursorShape::SwResize => CursorIcon::SwResize,
        CursorShape::SeResize => CursorIcon::SeResize,
        CursorShape::NResize => CursorIcon::NResize,
        CursorShape::SResize => CursorIcon::SResize,
        CursorShape::WResize => CursorIcon::WResize,
        CursorShape::EResize => CursorIcon::EResize,
    }
}

/// Compute safe logical viewport bounds from physical framebuffer pixels and scale factor.
pub fn safe_logical_bounds(phys_width: u32, phys_height: u32, scale_factor: f32) -> Rect {
    let scale = sanitize_scale_factor(scale_factor);
    if phys_width == 0 || phys_height == 0 {
        return Rect::from_xywh(0.0, 0.0, 0.0, 0.0);
    }
    Rect::from_xywh(
        0.0,
        0.0,
        (phys_width as f32 / scale).max(1.0),
        (phys_height as f32 / scale).max(1.0),
    )
}

fn physical_key_to_char(code: WinitPhysicalKeyCode) -> Option<char> {
    match code {
        WinitPhysicalKeyCode::KeyA => Some('a'),
        WinitPhysicalKeyCode::KeyB => Some('b'),
        WinitPhysicalKeyCode::KeyC => Some('c'),
        WinitPhysicalKeyCode::KeyD => Some('d'),
        WinitPhysicalKeyCode::KeyE => Some('e'),
        WinitPhysicalKeyCode::KeyF => Some('f'),
        WinitPhysicalKeyCode::KeyG => Some('g'),
        WinitPhysicalKeyCode::KeyH => Some('h'),
        WinitPhysicalKeyCode::KeyI => Some('i'),
        WinitPhysicalKeyCode::KeyJ => Some('j'),
        WinitPhysicalKeyCode::KeyK => Some('k'),
        WinitPhysicalKeyCode::KeyL => Some('l'),
        WinitPhysicalKeyCode::KeyM => Some('m'),
        WinitPhysicalKeyCode::KeyN => Some('n'),
        WinitPhysicalKeyCode::KeyO => Some('o'),
        WinitPhysicalKeyCode::KeyP => Some('p'),
        WinitPhysicalKeyCode::KeyQ => Some('q'),
        WinitPhysicalKeyCode::KeyR => Some('r'),
        WinitPhysicalKeyCode::KeyS => Some('s'),
        WinitPhysicalKeyCode::KeyT => Some('t'),
        WinitPhysicalKeyCode::KeyU => Some('u'),
        WinitPhysicalKeyCode::KeyV => Some('v'),
        WinitPhysicalKeyCode::KeyW => Some('w'),
        WinitPhysicalKeyCode::KeyX => Some('x'),
        WinitPhysicalKeyCode::KeyY => Some('y'),
        WinitPhysicalKeyCode::KeyZ => Some('z'),
        WinitPhysicalKeyCode::Digit0 => Some('0'),
        WinitPhysicalKeyCode::Digit1 => Some('1'),
        WinitPhysicalKeyCode::Digit2 => Some('2'),
        WinitPhysicalKeyCode::Digit3 => Some('3'),
        WinitPhysicalKeyCode::Digit4 => Some('4'),
        WinitPhysicalKeyCode::Digit5 => Some('5'),
        WinitPhysicalKeyCode::Digit6 => Some('6'),
        WinitPhysicalKeyCode::Digit7 => Some('7'),
        WinitPhysicalKeyCode::Digit8 => Some('8'),
        WinitPhysicalKeyCode::Digit9 => Some('9'),
        WinitPhysicalKeyCode::Backquote => Some('`'),
        WinitPhysicalKeyCode::Slash => Some('/'),
        WinitPhysicalKeyCode::Backslash => Some('\\'),
        WinitPhysicalKeyCode::Minus => Some('-'),
        WinitPhysicalKeyCode::Equal => Some('='),
        WinitPhysicalKeyCode::BracketLeft => Some('['),
        WinitPhysicalKeyCode::BracketRight => Some(']'),
        WinitPhysicalKeyCode::Semicolon => Some(';'),
        WinitPhysicalKeyCode::Quote => Some('\''),
        WinitPhysicalKeyCode::Comma => Some(','),
        WinitPhysicalKeyCode::Period => Some('.'),
        _ => None,
    }
}

/// Translate `winit` logical + physical key into RustCode `KeyCode`.
pub fn winit_key_to_keycode(
    logical_key: &Key,
    physical_key: Option<PhysicalKey>,
    modifiers: Modifiers,
) -> Option<KeyCode> {
    match logical_key {
        Key::Named(named) => match named {
            NamedKey::Enter => Some(KeyCode::Enter),
            NamedKey::Escape => Some(KeyCode::Escape),
            NamedKey::Backspace => Some(KeyCode::Backspace),
            NamedKey::Tab => Some(KeyCode::Tab),
            NamedKey::Space => Some(KeyCode::Space),
            NamedKey::Delete => Some(KeyCode::Delete),
            NamedKey::ArrowUp => Some(KeyCode::ArrowUp),
            NamedKey::ArrowDown => Some(KeyCode::ArrowDown),
            NamedKey::ArrowLeft => Some(KeyCode::ArrowLeft),
            NamedKey::ArrowRight => Some(KeyCode::ArrowRight),
            NamedKey::Home => Some(KeyCode::Home),
            NamedKey::End => Some(KeyCode::End),
            NamedKey::PageUp => Some(KeyCode::PageUp),
            NamedKey::PageDown => Some(KeyCode::PageDown),
            NamedKey::F1 => Some(KeyCode::F1),
            NamedKey::F2 => Some(KeyCode::F2),
            NamedKey::F3 => Some(KeyCode::F3),
            NamedKey::F4 => Some(KeyCode::F4),
            NamedKey::F5 => Some(KeyCode::F5),
            NamedKey::F6 => Some(KeyCode::F6),
            NamedKey::F7 => Some(KeyCode::F7),
            NamedKey::F8 => Some(KeyCode::F8),
            NamedKey::F9 => Some(KeyCode::F9),
            NamedKey::F10 => Some(KeyCode::F10),
            NamedKey::F11 => Some(KeyCode::F11),
            NamedKey::F12 => Some(KeyCode::F12),
            _ => None,
        },
        Key::Character(s) => {
            if s.as_str() == " " {
                return Some(KeyCode::Space);
            }
            if let Some(ch) = s.chars().next() {
                if ch.is_ascii_control() && modifiers.ctrl {
                    let b = ch as u8;
                    if (1..=26).contains(&b) {
                        return Some(KeyCode::Char((b'a' + (b - 1)) as char));
                    }
                    if let Some(PhysicalKey::Code(code)) = physical_key {
                        if let Some(mapped) = physical_key_to_char(code) {
                            return Some(KeyCode::Char(mapped));
                        }
                    }
                }
                return Some(KeyCode::Char(ch));
            }
            None
        }
        // Dead keys must never emit a character by falling back to physical key codes.
        Key::Dead(_) => None,
        _ => {
            if let Some(PhysicalKey::Code(code)) = physical_key {
                physical_key_to_char(code).map(KeyCode::Char)
            } else {
                None
            }
        }
    }
}

/// Translate a `winit` keyboard event into `InputEvent::KeyDown` or `InputEvent::KeyUp`.
pub fn translate_winit_key_event(
    logical_key: &Key,
    physical_key: Option<PhysicalKey>,
    text: Option<&str>,
    state: ElementState,
    modifiers: Modifiers,
) -> Option<InputEvent> {
    if matches!(logical_key, Key::Dead(_)) {
        return None;
    }
    let key = winit_key_to_keycode(logical_key, physical_key, modifiers)?;
    let mut key_ev = KeyEvent::new(key, modifiers);
    if !modifiers.ctrl && !modifiers.alt && !modifiers.meta {
        if let Some(t) = text {
            if !t.is_empty() && !t.chars().all(char::is_control) {
                key_ev.text = Some(t.to_string());
            }
        }
    } else {
        key_ev.text = None;
    }

    Some(match state {
        ElementState::Pressed => InputEvent::KeyDown(key_ev),
        ElementState::Released => InputEvent::KeyUp(key_ev),
    })
}

/// Translate `winit::event::Ime` into RustCode IME `InputEvent` variants.
pub fn translate_winit_ime(ime: &Ime) -> Option<InputEvent> {
    match ime {
        Ime::Preedit(text, cursor) => Some(InputEvent::ImePreedit {
            text: text.clone(),
            cursor: *cursor,
        }),
        Ime::Commit(text) => Some(InputEvent::ImeCommit(text.clone())),
        Ime::Enabled => Some(InputEvent::ImeEnabled),
        Ime::Disabled => Some(InputEvent::ImeDisabled),
    }
}

/// Translate `winit::event::MouseButton` into RustCode `MouseButton`.
pub fn translate_winit_mouse_button(button: WinitMouseButton) -> Option<MouseButton> {
    match button {
        WinitMouseButton::Left => Some(MouseButton::Left),
        WinitMouseButton::Right => Some(MouseButton::Right),
        WinitMouseButton::Middle => Some(MouseButton::Middle),
        _ => None,
    }
}

/// Translate `winit::event::MouseScrollDelta` into `InputEvent::ScrollWheel`.
pub fn translate_winit_mouse_wheel(
    delta: MouseScrollDelta,
    cursor_pos: Point,
    modifiers: Modifiers,
    line_height: f32,
    scale_factor: f32,
) -> InputEvent {
    let safe_line_h = if line_height.is_finite() && line_height > 0.0 {
        line_height
    } else {
        20.0
    };
    let safe_scale = sanitize_scale_factor(scale_factor);
    let (dx, dy) = match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            let sx = if x.is_finite() { x * safe_line_h * 3.0 } else { 0.0 };
            let sy = if y.is_finite() { y * safe_line_h * 3.0 } else { 0.0 };
            (sx, sy)
        }
        MouseScrollDelta::PixelDelta(pos) => {
            let sx = if pos.x.is_finite() {
                (pos.x as f32) / safe_scale
            } else {
                0.0
            };
            let sy = if pos.y.is_finite() {
                (pos.y as f32) / safe_scale
            } else {
                0.0
            };
            (sx, sy)
        }
    };
    InputEvent::ScrollWheel(ScrollEvent {
        position: cursor_pos,
        delta_x: dx,
        delta_y: dy,
        modifiers,
    })
}

fn attach_webviews_to_window<W>(
    window: &mut WorkbenchWindow,
    os_window: &Arc<W>,
    attached: &mut HashSet<String>,
) where
    W: HasWindowHandle + HasDisplayHandle,
{
    let mut live_ids = HashSet::new();
    for (id, wv) in &mut window.view.editor_area.webviews {
        live_ids.insert(id.clone());
        if !attached.contains(id) {
            if let Err(err) = wv.upgrade_to_wry(Some(os_window)) {
                eprintln!("Warning: failed to attach WryWebviewBackend '{id}': {err}");
            }
            attached.insert(id.clone());
        }
    }
    for ((group_id, id), wv) in &mut window.view.editor_area.split_webviews {
        let key = format!("split:{group_id}:{id}");
        live_ids.insert(key.clone());
        if !attached.contains(&key) {
            if let Err(err) = wv.upgrade_to_wry(Some(os_window)) {
                eprintln!("Warning: failed to attach split WryWebviewBackend '{key}': {err}");
            }
            attached.insert(key);
        }
    }
    for (id, wv) in &mut window.view.sidebar_webview_editors {
        let key = format!("sidebar:{id}");
        live_ids.insert(key.clone());
        if !attached.contains(&key) {
            if let Err(err) = wv.upgrade_to_wry(Some(os_window)) {
                eprintln!("Warning: failed to attach sidebar WryWebviewBackend '{id}': {err}");
            }
            attached.insert(key);
        }
    }
    attached.retain(|k| live_ids.contains(k));
}

struct ManagedDesktopWindow {
    logical_id: u64,
    window: WorkbenchWindow,
    os_window: Arc<Window>,
    surface: Option<WgpuRenderSurface>,
    accesskit_adapter: accesskit_winit::Adapter,
    accesskit_bridge: AccessKitBridge,
    accesskit_active: bool,
    last_ime_allowed: bool,
    last_ime_cursor_area: Option<Rect>,
    modifiers: Modifiers,
    cursor_pos: Point,
    click_tracker: ClickTracker,
    start_instant: Instant,
    scale_factor: f32,
    bounds: Rect,
    attached_webviews: HashSet<String>,
    shutdown_done: bool,
    occluded: bool,
    minimized: bool,
    last_cursor: CursorIcon,
    applied_title_bar_style: TitleBarStyle,
    last_os_title: String,
    last_dirty: bool,
    last_normal_bounds: Option<(Option<(i32, i32)>, u32, u32)>,
    hovered_drop_files: Vec<PathBuf>,
    caret_blink_on: bool,
    last_caret_blink: Instant,
    last_presented_scene: Option<Scene>,
    pending_scene: Option<Scene>,
}

fn sync_ime_state(win: &mut ManagedDesktopWindow) {
    let allowed = win.window.is_editable_focused();
    if allowed != win.last_ime_allowed {
        win.os_window.set_ime_allowed(allowed);
        win.last_ime_allowed = allowed;
        if !allowed {
            win.last_ime_cursor_area = None;
        }
    }
    if allowed && win.bounds.is_finite_positive() {
        let area = win.window.ime_cursor_area(win.bounds);
        if area != win.last_ime_cursor_area {
            if let Some(r) = area {
                win.os_window.set_ime_cursor_area(
                    LogicalPosition::new(f64::from(r.min_x()), f64::from(r.min_y())),
                    LogicalSize::new(
                        f64::from(r.width().max(1.0)),
                        f64::from(r.height().max(1.0)),
                    ),
                );
            }
            win.last_ime_cursor_area = area;
        }
    }
}

fn can_present_window(win: &ManagedDesktopWindow) -> bool {
    !win.occluded
        && !win.minimized
        && !win.os_window.is_minimized().unwrap_or(false)
        && win.bounds.is_finite_positive()
}

fn reset_caret_blink(win: &mut ManagedDesktopWindow) {
    win.caret_blink_on = true;
    win.last_caret_blink = Instant::now();
    win.window.view.set_caret_blink_visible(true);
}

fn schedule_redraw_if_damaged(win: &mut ManagedDesktopWindow) {
    if !can_present_window(win) {
        return;
    }
    let size = Size::new(win.bounds.width(), win.bounds.height());
    let started = Instant::now();
    let scene = win.window.build_scene(size);
    rustcode_workbench::window::report_slow("layout", started);
    if win.last_presented_scene.as_ref() != Some(&scene) {
        win.pending_scene = Some(scene);
        win.request_redraw();
    }
}

fn update_normal_window_bounds(win: &mut ManagedDesktopWindow) {
    if win.os_window.is_maximized() || win.os_window.fullscreen().is_some() {
        return;
    }
    let phys = win.os_window.inner_size();
    if phys.width > 0 && phys.height > 0 {
        let pos = win.os_window.outer_position().ok().map(|p| (p.x, p.y));
        win.last_normal_bounds = Some((pos, phys.width, phys.height));
    }
}

fn capture_persisted_window_state(win: &ManagedDesktopWindow) -> PersistedWindowState {
    let maximized = win.os_window.is_maximized();
    let fullscreen = win.os_window.fullscreen().is_some();
    let (pos, width, height) = if let Some((norm_pos, nw, nh)) = win.last_normal_bounds {
        (norm_pos, nw, nh)
    } else {
        let phys = win.os_window.inner_size();
        let pos = win.os_window.outer_position().ok().map(|p| (p.x, p.y));
        (
            pos,
            if phys.width > 0 { phys.width } else { 1280 },
            if phys.height > 0 { phys.height } else { 800 },
        )
    };
    PersistedWindowState {
        x: pos.map(|(x, _)| x),
        y: pos.map(|(_, y)| y),
        width,
        height,
        maximized,
        fullscreen,
    }
}

fn save_native_window_state(win: &ManagedDesktopWindow) {
    let ws_root = win
        .window
        .view
        .workspace
        .folders()
        .first()
        .map(|f| f.path.as_path());
    let key = workspace_storage_key(ws_root);
    let state = capture_persisted_window_state(win);
    let _ = save_window_state(win.window.storage_backend.as_ref(), Some(&key), &state);
}

fn sync_native_window_state(win: &mut ManagedDesktopWindow) {
    if win.window.pending_window_drag_request {
        win.window.pending_window_drag_request = false;
        if win.os_window.fullscreen().is_none() {
            let _ = win.os_window.drag_window();
        }
    }
    if win.window.pending_window_minimize_request {
        win.window.pending_window_minimize_request = false;
        win.os_window.set_minimized(true);
        win.minimized = true;
    }
    if win.window.pending_window_maximize_toggle_request {
        win.window.pending_window_maximize_toggle_request = false;
        if win.os_window.fullscreen().is_some() {
            win.os_window.set_fullscreen(None);
        } else {
            let next = !win.os_window.is_maximized();
            win.os_window.set_maximized(next);
        }
    }
    if win.window.pending_window_fullscreen_toggle_request {
        win.window.pending_window_fullscreen_toggle_request = false;
        let next_fs = if win.os_window.fullscreen().is_some() {
            None
        } else {
            Some(Fullscreen::Borderless(None))
        };
        win.os_window.set_fullscreen(next_fs);
    }

    win.window.is_fullscreen = win.os_window.fullscreen().is_some();
    win.window.view.title_bar.is_maximized = win.os_window.is_maximized();

    let style = win.window.title_bar_style();
    if style != win.applied_title_bar_style {
        win.applied_title_bar_style = style;
        #[cfg(not(target_os = "macos"))]
        win.os_window.set_decorations(style == TitleBarStyle::Native);
        #[cfg(target_os = "macos")]
        win.os_window.set_decorations(true);
    }

    let desired_title = win.window.formatted_window_title();
    if desired_title != win.last_os_title {
        win.os_window.set_title(&desired_title);
        win.last_os_title = desired_title;
    }
    let desired_dirty = win.window.is_active_editor_dirty();
    if desired_dirty != win.last_dirty {
        win.last_dirty = desired_dirty;
        #[cfg(target_os = "macos")]
        win.os_window.set_document_edited(desired_dirty);
    }
}

fn update_window_cursor(win: &mut ManagedDesktopWindow) {
    if win.occluded || win.minimized || !win.bounds.is_finite_positive() {
        return;
    }
    let icon = if !win.os_window.is_decorated()
        && !win.os_window.is_maximized()
        && win.os_window.fullscreen().is_none()
        && win.window.view.active_sash.is_none()
        && !win
            .window
            .view
            .editor_area
            .active_tab_drag
            .as_ref()
            .is_some_and(|d| d.active)
        && win.window.view.editor_area.active_sash_drag.is_none()
        && !win.window.view.has_modal_overlay()
    {
        if let Some(dir) = hit_test_resize_border(win.cursor_pos, win.bounds, RESIZE_BORDER_PX) {
            CursorIcon::from(dir)
        } else {
            cursor_shape_to_winit(win.window.view.cursor_shape_at(win.cursor_pos, win.bounds))
        }
    } else {
        cursor_shape_to_winit(win.window.view.cursor_shape_at(win.cursor_pos, win.bounds))
    };

    if icon != win.last_cursor {
        win.last_cursor = icon;
        win.os_window.set_cursor(icon);
    }
}

fn recreate_window_surface(win: &mut ManagedDesktopWindow) {
    let phys = win.os_window.inner_size();
    if phys.width == 0 || phys.height == 0 {
        return;
    }
    win.surface = None;
    win.surface = match WgpuRenderSurface::new_for_window(
        Arc::clone(&win.os_window),
        phys.width,
        phys.height,
        win.scale_factor,
    ) {
        Ok(s) => Some(s),
        Err(hw_err) => {
            eprintln!("Warning: GPU surface recreation failed ({hw_err}), trying software fallback");
            match WgpuRenderSurface::new_for_window_software(
                Arc::clone(&win.os_window),
                phys.width,
                phys.height,
                win.scale_factor,
            ) {
                Ok(s) => Some(s),
                Err(sw_err) => {
                    eprintln!("Error: software GPU fallback surface recreation failed: {sw_err}");
                    None
                }
            }
        }
    };
    win.last_presented_scene = None;
}

impl ManagedDesktopWindow {
    fn request_redraw(&self) {
        self.os_window.request_redraw();
    }
}

/// Window frames presented before `--smoke-screenshot` captures, unless `--smoke-frames` is given.
const DEFAULT_SMOKE_FRAMES: u32 = 10;
/// A `--smoke-screenshot` run that takes longer than this fails instead of hanging.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(180);

/// Runtime ticks handled during a smoke run: tells a stuck event loop from missing frames.
static SMOKE_TICKS: AtomicU32 = AtomicU32::new(0);

/// Set while a runtime tick is queued or being handled.
static TICK_PENDING: AtomicBool = AtomicBool::new(false);
/// Longest tick of a smoke run, for its timeout report.
static SMOKE_SLOWEST_TICK_MS: AtomicU32 = AtomicU32::new(0);

/// Report how far a `--smoke-screenshot` run got.
fn smoke_trace(stage: &str) {
    eprintln!("smoke: {stage}");
}

struct SmokeCapture {
    path: PathBuf,
    frames_remaining: u32,
}

/// Render the window's workbench into a headless surface of the same size and save it as PNG.
/// Fails when the window has no GPU surface or the frame is a single flat colour.
fn capture_smoke_screenshot(win: &mut ManagedDesktopWindow, path: &Path) -> Result<(), String> {
    if win.surface.is_none() {
        return Err("The desktop window has no GPU surface".to_string());
    }
    let phys = win.os_window.inner_size();
    let mut headless = WgpuRenderSurface::new_headless(phys.width, phys.height, win.scale_factor)?;
    let _ = win.window.render(&mut headless);
    let rgba = headless.read_rgba()?;
    let first = rgba.get(..4).ok_or_else(|| "Empty screenshot".to_string())?;
    if rgba.chunks_exact(4).all(|px| px == first) {
        return Err("Screenshot is a single flat colour; nothing was drawn".to_string());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    headless.save_png(path)
}

/// Progress through a `--test-driver` script; one step runs per runtime tick.
struct DriverState {
    steps: Vec<DriverStep>,
    next: usize,
    wait_ticks: u32,
    /// Deadline, redraw count at the start and allowed redraws of an idle check.
    idle: Option<(Instant, u64, u32)>,
    max_frame: Duration,
    report: DriverReport,
    report_path: PathBuf,
}

impl DriverState {
    fn record(&mut self, outcome: Result<String, String>) {
        let Some(step) = self.steps.get(self.next).cloned() else {
            return;
        };
        let (ok, message) = match outcome {
            Ok(message) => (true, message),
            Err(message) => (false, message),
        };
        self.report.steps.push(StepResult {
            index: self.next,
            step,
            ok,
            message,
        });
        self.next += 1;
    }
}

/// Everything the window does for one input event, whether it came from the OS or a script.
fn deliver_input(win: &mut ManagedDesktopWindow, event: &InputEvent) {
    reset_caret_blink(win);
    win.window.dispatch_event(event, win.bounds);
    after_user_action(win);
}

/// Bring a window forward to show the prompt that holds up closing it.
fn show_close_prompt(win: &mut ManagedDesktopWindow) {
    if win.os_window.is_minimized().unwrap_or(false) {
        win.os_window.set_minimized(false);
    }
    win.minimized = false;
    win.os_window.focus_window();
    after_user_action(win);
}

fn after_user_action(win: &mut ManagedDesktopWindow) {
    attach_webviews_to_window(&mut win.window, &win.os_window, &mut win.attached_webviews);
    win.window
        .sync_webview_presentation(win.bounds, can_present_window(win), false);
    sync_native_window_state(win);
    sync_ime_state(win);
    schedule_redraw_if_damaged(win);
}

/// Open a dropped file or add a dropped folder. Returns `true` when workspace roots changed.
fn apply_dropped_path(win: &mut ManagedDesktopWindow, path: &Path) -> bool {
    // Tells a drop that never arrived (e.g. blocked by Windows) from one that failed.
    eprintln!(
        "drop: received a {}",
        if path.is_dir() { "folder" } else { "file" }
    );
    let mut roots_changed = false;
    if path.is_dir() {
        if win.window.view.workspace.folders().is_empty() {
            win.window.request_open_folder(path);
        } else {
            let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
            win.window.view.workspace.add_folder(cleaned, None);
            win.window
                .view
                .explorer
                .model
                .sync_from_workspace(&win.window.view.workspace);
        }
        let _ = win.window.storage_backend.add_recent_workspace(path);
        roots_changed = true;
    } else {
        win.window.open_path(path, false);
    }
    win.window.sync_all();
    after_user_action(win);
    roots_changed
}

/// Compare the layout width of the cursor line with what the renderer actually shapes.
fn caret_glyph_difference(win: &mut ManagedDesktopWindow) -> Result<f32, String> {
    let metrics = win.window.font_metrics.clone();
    let (line, tab_size) = {
        let editor = win
            .window
            .view
            .editor_area
            .active_editor()
            .ok_or_else(|| "No active editor".to_string())?;
        let position = editor.primary_position();
        let line = editor
            .buffer
            .read()
            .get_line_content(position.line)
            .unwrap_or_default();
        (line, editor.tab_size)
    };
    let layout_width = metrics.line_full_width(&line, tab_size);
    let surface = win
        .surface
        .as_mut()
        .ok_or_else(|| "No GPU surface".to_string())?;
    let run = GlyphRun::new(
        line,
        Point::zero(),
        win.bounds,
        Rgba::new(1.0, 1.0, 1.0, 1.0),
        metrics.font_size,
    )
    .with_font_metrics(&metrics);
    let shaped = surface.shape_glyph_run(&run).total_advance_width;
    Ok((layout_width - shaped).abs())
}

fn check(condition: bool, message: String) -> Result<String, String> {
    if condition {
        Ok(message)
    } else {
        Err(message)
    }
}

/// Run an immediate step. `AssertIdleRedraws` is handled by the caller.
fn run_driver_step(
    win: &mut ManagedDesktopWindow,
    driver: &mut DriverState,
    step: &DriverStep,
) -> Result<String, String> {
    let done = Ok(String::new());
    match step {
        DriverStep::Key(chord) => {
            let event = key_event(chord)?;
            deliver_input(win, &event);
            done
        }
        DriverStep::Text(text) => {
            for c in text.chars() {
                let key = match c {
                    ' ' => KeyCode::Space,
                    '\n' => KeyCode::Enter,
                    other => KeyCode::Char(other.to_ascii_lowercase()),
                };
                let mut event = KeyEvent::new(key, Modifiers::none());
                event.text = (c != '\n').then(|| c.to_string());
                deliver_input(win, &InputEvent::KeyDown(event));
            }
            done
        }
        DriverStep::Click { x, y } => {
            let at = Point::new(*x, *y);
            win.cursor_pos = at;
            let down = MouseEvent::new(at, MouseButton::Left).with_click_count(1);
            deliver_input(win, &InputEvent::MouseDown(down));
            deliver_input(win, &InputEvent::MouseUp(MouseEvent::new(at, MouseButton::Left)));
            done
        }
        DriverStep::Move { x, y } => {
            win.cursor_pos = Point::new(*x, *y);
            let event = InputEvent::MouseMove(MouseMoveEvent {
                position: win.cursor_pos,
            });
            win.window.dispatch_event(&event, win.bounds);
            update_window_cursor(win);
            schedule_redraw_if_damaged(win);
            done
        }
        DriverStep::Scroll { x, y, dy } => {
            let event = InputEvent::ScrollWheel(ScrollEvent {
                position: Point::new(*x, *y),
                delta_x: 0.0,
                delta_y: *dy,
                modifiers: Modifiers::none(),
            });
            win.window.dispatch_event(&event, win.bounds);
            schedule_redraw_if_damaged(win);
            done
        }
        DriverStep::Command(command) => {
            win.window.handle_builtin_command_effects(command);
            after_user_action(win);
            done
        }
        DriverStep::Open(path) => {
            let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
            let opened = win.window.open_path(&absolute, false);
            after_user_action(win);
            check(opened, format!("open {path}"))
        }
        DriverStep::Drop(path) => {
            let path = std::path::absolute(path).map_err(|e| e.to_string())?;
            if !path.exists() {
                return Err(format!("{} does not exist", path.display()));
            }
            apply_dropped_path(win, &path);
            done
        }
        DriverStep::WaitFrames(ticks) => {
            driver.wait_ticks = *ticks;
            done
        }
        DriverStep::AssertTitleContains(expected) => {
            sync_native_window_state(win);
            check(
                win.last_os_title.contains(expected.as_str()),
                format!("title is '{}'", win.last_os_title),
            )
        }
        DriverStep::AssertDecorated(expected) => {
            let decorated = win.os_window.is_decorated();
            check(decorated == *expected, format!("decorated = {decorated}"))
        }
        DriverStep::AssertActiveEditor(expected) => {
            let title = win
                .window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.title.clone())
                .unwrap_or_default();
            check(title == *expected, format!("active editor is '{title}'"))
        }
        DriverStep::AssertCaretMatchesGlyphs(tolerance) => {
            let difference = caret_glyph_difference(win)?;
            check(
                difference <= *tolerance,
                format!("layout and glyphs differ by {difference} px"),
            )
        }
        DriverStep::AssertIdleRedraws { .. } => done,
        DriverStep::AssertMaxFrameMs(limit) => {
            let slowest = driver.max_frame.as_secs_f64() * 1000.0;
            driver.max_frame = Duration::ZERO;
            check(slowest <= *limit, format!("slowest frame {slowest:.1} ms"))
        }
        DriverStep::Resize { width, height } => {
            let size = LogicalSize::new(f64::from(*width), f64::from(*height));
            let _ = win.os_window.request_inner_size(size);
            done
        }
        DriverStep::AssertWindowSize { width, height } => {
            let size = win
                .os_window
                .inner_size()
                .to_logical::<f64>(win.os_window.scale_factor());
            check(
                (size.width - f64::from(*width)).abs() <= 2.0
                    && (size.height - f64::from(*height)).abs() <= 2.0,
                format!("window is {} x {}", size.width, size.height),
            )
        }
        DriverStep::AssertFullScreen(expected) => {
            let full_screen = win.os_window.fullscreen().is_some();
            check(full_screen == *expected, format!("full screen is {full_screen}"))
        }
        DriverStep::MoveWindow { x, y } => {
            win.os_window.set_outer_position(PhysicalPosition::new(*x, *y));
            done
        }
        DriverStep::AssertWindowPosition { x, y } => {
            let position = win.os_window.outer_position().map_err(|e| e.to_string())?;
            check(
                (position.x - x).abs() <= 8 && (position.y - y).abs() <= 8,
                format!("window is at {}, {}", position.x, position.y),
            )
        }
        DriverStep::Screenshot(name) => {
            let path = driver.report_path.with_file_name(name);
            capture_smoke_screenshot(win, &path)?;
            Ok(path.display().to_string())
        }
    }
}

struct DesktopApp {
    context: RustCodeContext,
    runtime_loop: RuntimeLoop,
    storage_backend: Arc<dyn StorageBackend>,
    clipboard_backend: Arc<dyn ClipboardBackend>,
    file_dialog_backend: Arc<dyn FileDialogBackend>,
    /// Trusted folders as the first window knows them, to share with the others.
    trust_service: WorkspaceTrustService,
    initial_window: Option<WorkbenchWindow>,
    windows: HashMap<WindowId, ManagedDesktopWindow>,
    logical_to_winit: HashMap<u64, WindowId>,
    window_manager: WindowManager,
    ipc_server: Option<SingleInstanceIpcServer>,
    proxy: EventLoopProxy<DesktopWakeEvent>,
    ticker_started: bool,
    runtime_shutdown_done: bool,
    smoke: Option<SmokeCapture>,
    smoke_result: Option<Result<(), String>>,
    driver: Option<DriverState>,
    driver_result: Option<Result<(), String>>,
    /// The application menu; it must outlive the event loop.
    #[cfg(target_os = "macos")]
    native_menu: Option<muda::Menu>,
}

impl DesktopApp {
    fn new(
        bootstrapped: BootstrappedApp,
        proxy: EventLoopProxy<DesktopWakeEvent>,
        ipc_server: Option<SingleInstanceIpcServer>,
    ) -> Self {
        let storage_backend = Arc::clone(&bootstrapped.window.storage_backend);
        let clipboard_backend = Arc::clone(&bootstrapped.window.clipboard_backend);
        let file_dialog_backend = Arc::clone(&bootstrapped.window.file_dialog_backend);
        let trust_service = bootstrapped.window.trust_service.for_new_window();
        Self {
            trust_service,
            context: bootstrapped.context,
            runtime_loop: bootstrapped.runtime_loop,
            storage_backend,
            clipboard_backend,
            file_dialog_backend,
            initial_window: Some(bootstrapped.window),
            windows: HashMap::new(),
            logical_to_winit: HashMap::new(),
            window_manager: WindowManager::new(),
            ipc_server,
            proxy,
            ticker_started: false,
            runtime_shutdown_done: false,
            smoke: None,
            smoke_result: None,
            driver: None,
            driver_result: None,
            #[cfg(target_os = "macos")]
            native_menu: None,
        }
    }

    #[cfg(target_os = "macos")]
    fn install_native_menu(&mut self) {
        if self.native_menu.is_some() {
            return;
        }
        let Some(win) = self.windows.values().next() else {
            return;
        };
        let model = crate::native_menu::menu_model(
            &rustcode_workbench::titlebar::TitleBarView::default_menus(),
            &win.window.keybindings,
        );
        let proxy = self.proxy.clone();
        match crate::native_menu::install(&model, move |command| {
            let _ = proxy.send_event(DesktopWakeEvent::MenuCommand(command));
        }) {
            Ok(menu) => self.native_menu = Some(menu),
            Err(err) => eprintln!("Warning: could not create the application menu: {err}"),
        }
    }

    fn spawn_os_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        mut wb_window: WorkbenchWindow,
    ) -> Result<WindowId, String> {
        wb_window.background_git = true;
        wb_window.confirm_dirty_close = true;
        wb_window.set_text_measurer(rustcode_platform::render::desktop_text_measurer());
        wb_window.enable_desktop_title_bar_management();
        // The menus live in the application menu bar on macOS.
        #[cfg(target_os = "macos")]
        wb_window.view.title_bar.menus.clear();

        let title_bar_style = wb_window.title_bar_style();
        let initial_title = wb_window.formatted_window_title();
        let restore_mode = wb_window
            .config
            .get::<String>("window.restoreWindows")
            .map(|s| WindowRestoreMode::from_config_str(&s))
            .unwrap_or_default();

        let restored_state = if self.smoke.is_none()
            && restore_mode.should_restore_window_geometry()
        {
            let ws_root = wb_window
                .view
                .workspace
                .folders()
                .first()
                .map(|f| f.path.as_path());
            let ws_key = workspace_storage_key(ws_root);
            load_window_state(self.storage_backend.as_ref(), Some(&ws_key))
                .ok()
                .flatten()
                .map(|raw| {
                    let monitors: Vec<(i32, i32, u32, u32)> = event_loop
                        .available_monitors()
                        .map(|m| {
                            let p = m.position();
                            let s = m.size();
                            (p.x, p.y, s.width, s.height)
                        })
                        .collect();
                    sanitize_window_state(raw, &monitors)
                })
        } else {
            None
        };

        let mut attrs = WindowAttributes::default()
            .with_title(initial_title.clone())
            .with_visible(false)
            .with_theme(None);

        if let Some(ref state) = restored_state {
            attrs = attrs.with_inner_size(PhysicalSize::new(state.width, state.height));
            if let (Some(x), Some(y)) = (state.x, state.y) {
                attrs = attrs.with_position(PhysicalPosition::new(x, y));
            }
            if state.fullscreen {
                attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
            } else if state.maximized {
                attrs = attrs.with_maximized(true);
            }
        } else {
            attrs = attrs.with_inner_size(LogicalSize::new(1280.0, 800.0));
        }

        #[cfg(target_os = "macos")]
        {
            attrs = attrs.with_decorations(true);
            if title_bar_style == TitleBarStyle::Custom {
                attrs = attrs
                    .with_titlebar_transparent(true)
                    .with_fullsize_content_view(true)
                    .with_title_hidden(true);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            attrs = attrs.with_decorations(title_bar_style == TitleBarStyle::Native);
        }

        let created = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("Failed to create desktop window: {e}"))?,
        );
        // `accesskit_winit::Adapter` must be created while the window is still hidden.
        let accesskit_adapter = accesskit_winit::Adapter::with_event_loop_proxy(
            event_loop,
            &created,
            self.proxy.clone(),
        );
        created.set_visible(true);

        if let Some(os_theme) = created.theme() {
            wb_window.apply_os_theme_changed(matches!(os_theme, Theme::Dark));
        }
        let synced_title = wb_window.formatted_window_title();
        created.set_title(&synced_title);
        let initial_dirty = wb_window.is_active_editor_dirty();
        #[cfg(target_os = "macos")]
        created.set_document_edited(initial_dirty);
        wb_window.is_fullscreen = created.fullscreen().is_some();
        wb_window.view.title_bar.is_maximized = created.is_maximized();

        let ime_allowed = wb_window.is_editable_focused();
        created.set_ime_allowed(ime_allowed);
        let scale = sanitize_scale_factor(created.scale_factor() as f32);
        let phys = created.inner_size();
        let bounds = safe_logical_bounds(phys.width, phys.height, scale);

        let surface = match WgpuRenderSurface::new_for_window(
            Arc::clone(&created),
            phys.width,
            phys.height,
            scale,
        ) {
            Ok(s) => Some(s),
            Err(err) => {
                eprintln!("Failed to initialize WgpuRenderSurface: {err}");
                None
            }
        };

        let mut attached_webviews = HashSet::new();
        attach_webviews_to_window(&mut wb_window, &created, &mut attached_webviews);
        wb_window.sync_webview_presentation(bounds, true, true);
        created.request_redraw();

        let roots = wb_window
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        let logical_id = self.window_manager.register_window(roots);
        let winit_id = created.id();
        self.logical_to_winit.insert(logical_id, winit_id);
        let initial_normal_bounds = restored_state
            .as_ref()
            .map(|s| (s.x.zip(s.y), s.width, s.height))
            .or_else(|| {
                if !created.is_maximized()
                    && created.fullscreen().is_none()
                    && phys.width > 0
                    && phys.height > 0
                {
                    let pos = created.outer_position().ok().map(|p| (p.x, p.y));
                    Some((pos, phys.width, phys.height))
                } else {
                    None
                }
            });
        let mut managed = ManagedDesktopWindow {
            logical_id,
            window: wb_window,
            os_window: created,
            surface,
            accesskit_adapter,
            accesskit_bridge: AccessKitBridge::new(),
            accesskit_active: false,
            last_ime_allowed: ime_allowed,
            last_ime_cursor_area: None,
            modifiers: Modifiers::none(),
            cursor_pos: Point::zero(),
            click_tracker: ClickTracker::default(),
            start_instant: Instant::now(),
            scale_factor: scale,
            bounds,
            attached_webviews,
            shutdown_done: false,
            occluded: false,
            minimized: phys.width == 0 || phys.height == 0,
            last_cursor: CursorIcon::Default,
            applied_title_bar_style: title_bar_style,
            last_os_title: synced_title,
            last_dirty: initial_dirty,
            last_normal_bounds: initial_normal_bounds,
            hovered_drop_files: Vec::new(),
            caret_blink_on: true,
            last_caret_blink: Instant::now(),
            last_presented_scene: None,
            pending_scene: None,
        };
        sync_ime_state(&mut managed);
        self.windows.insert(winit_id, managed);
        Ok(winit_id)
    }

    /// A window beside the first one, wired up as the desktop needs it.
    fn new_secondary_window(&mut self) -> WorkbenchWindow {
        let mut window = self
            .context
            .create_window()
            .with_storage_backend(Arc::clone(&self.storage_backend))
            .with_clipboard_backend(Arc::clone(&self.clipboard_backend))
            .with_file_dialog_backend(Arc::clone(&self.file_dialog_backend));
        self.runtime_loop.register_contributed_command_stubs(&mut window);
        // Before any folder opens: without it every folder counts as trusted.
        window.set_trust_service(self.trust_service.for_new_window());
        window.background_git = true;
        window.confirm_dirty_close = true;
        window
    }

    fn backups_root(&self) -> Option<PathBuf> {
        self.runtime_loop
            .app_paths
            .as_ref()
            .map(|paths| paths.backups_dir())
    }

    fn create_window_for_request(
        &mut self,
        event_loop: &ActiveEventLoop,
        req: Option<&OpenRequest>,
    ) {
        let mut wb_win = self.new_secondary_window();
        // Two windows on one folder would overwrite each other's backups, so the second
        // keeps its own in memory and asks before closing.
        let folder_open_already = req.is_some_and(|req| {
            req.paths.iter().filter(|p| p.is_dir()).any(|path| {
                self.windows.values().any(|win| {
                    let folders = win.window.view.workspace.folders();
                    folders
                        .iter()
                        .any(|f| rustcode_platform::paths_equivalent(&f.path, path))
                })
            })
        });
        if !folder_open_already {
            if let Some(root) = self.backups_root() {
                wb_win.set_backup_service(Arc::new(BackupService::for_new_window(root)));
            }
        }
        if let Some(open_req) = req {
            apply_open_request(&mut wb_win, open_req);
            if !wb_win.view.workspace.folders().is_empty() {
                wb_win.restore_workspace_backups();
                let _ = wb_win.maybe_show_startup_trust_prompt();
            }
        }
        if let Err(err) = self.spawn_os_window(event_loop, wb_win) {
            eprintln!("Failed spawning secondary window: {err}");
        }
    }

    /// A first window with nothing of its own takes the first backups left behind, so that
    /// no blank window opens beside them.
    fn restore_into_blank_window(&self, window: &mut WorkbenchWindow) {
        if !window.view.workspace.folders().is_empty() || window.has_unsaved_editors() {
            return;
        }
        let Some(root) = self.backups_root() else {
            return;
        };
        let own = window.backup_service.workspace_dir();
        let Some(stored) = BackupService::stored_windows(&root).into_iter().find(|stored| {
            own.as_ref() != Some(&root.join(&stored.dir))
                && stored.folder.as_ref().is_none_or(|folder| folder.is_dir())
        }) else {
            return;
        };
        match &stored.folder {
            Some(folder) => window.open_workspace(folder),
            // The service stays: the crash handler holds it too.
            None => window.backup_service.use_empty_dir(stored.dir),
        }
        window.restore_workspace_backups();
        let _ = window.maybe_show_startup_trust_prompt();
    }

    /// Open a window for each set of backups left behind, as VS Code does at startup.
    /// `restored` is the directory the first window already looked after.
    fn reopen_backed_up_windows(&mut self, event_loop: &ActiveEventLoop, restored: Option<PathBuf>) {
        let Some(root) = self.backups_root() else {
            return;
        };
        for stored in BackupService::stored_windows(&root) {
            if restored.as_ref() == Some(&root.join(&stored.dir)) {
                continue;
            }
            let mut window = self.new_secondary_window();
            if let Some(folder) = &stored.folder {
                // A folder that is gone keeps its backups until it is back.
                if !folder.is_dir() {
                    continue;
                }
                window.open_workspace(folder);
            }
            window.set_backup_service(Arc::new(BackupService::reopen(root.clone(), &stored)));
            if window.restore_workspace_backups() == 0 {
                continue;
            }
            let _ = window.maybe_show_startup_trust_prompt();
            if let Err(err) = self.spawn_os_window(event_loop, window) {
                eprintln!("Failed reopening a window with unsaved files: {err}");
            }
        }
    }

    fn close_window(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId) {
        let will_exit = self.windows.len() <= 1;
        if let Some(mut win) = self.windows.remove(&window_id) {
            if !win.shutdown_done {
                win.shutdown_done = true;
                save_native_window_state(&win);
                finalize_window_hot_exit(&mut win.window, will_exit);
                let _ = save_workbench_state(&win.window);
            }
            self.logical_to_winit.remove(&win.logical_id);
            self.window_manager.unregister_window(win.logical_id);
        }
        if self.windows.is_empty() {
            self.perform_global_shutdown();
            event_loop.exit();
        }
    }

    fn perform_global_shutdown(&mut self) {
        if self.runtime_shutdown_done {
            return;
        }
        self.runtime_shutdown_done = true;
        if !self.windows.is_empty() {
            for w in self.windows.values_mut() {
                if !w.shutdown_done {
                    w.shutdown_done = true;
                    save_native_window_state(w);
                    finalize_window_hot_exit(&mut w.window, true);
                    let _ = save_workbench_state(&w.window);
                }
            }
            if let Some(first) = self.windows.values_mut().next() {
                self.runtime_loop.shutdown(&mut first.window);
            }
        } else if let Some(mut init) = self.initial_window.take() {
            let _ = save_workbench_state(&init);
            self.runtime_loop.shutdown(&mut init);
        } else {
            let mut dummy = self.context.create_window();
            self.runtime_loop.shutdown(&mut dummy);
        }
    }

    /// Advance the test script by at most one step; finish and exit after the last one.
    fn drive_test(&mut self, event_loop: &ActiveEventLoop) {
        let Some(driver) = self.driver.as_mut() else {
            return;
        };
        let Some(win) = self.windows.values_mut().next() else {
            return;
        };
        if driver.wait_ticks > 0 {
            driver.wait_ticks -= 1;
            return;
        }
        if let Some((deadline, start, max)) = driver.idle {
            if Instant::now() < deadline {
                return;
            }
            driver.idle = None;
            let seen = driver.report.redraws - start;
            driver.record(check(
                seen <= u64::from(max),
                format!("{seen} redraws while idle"),
            ));
            return;
        }
        if let Some(step) = driver.steps.get(driver.next).cloned() {
            if let DriverStep::AssertIdleRedraws { ms, max } = step {
                let deadline = Instant::now() + Duration::from_millis(ms);
                driver.idle = Some((deadline, driver.report.redraws, max));
                return;
            }
            let outcome = run_driver_step(win, driver, &step);
            driver.record(outcome);
            // Give the input one tick to be presented before the next step.
            driver.wait_ticks = driver.wait_ticks.max(1);
            return;
        }

        let Some(mut driver) = self.driver.take() else {
            return;
        };
        driver.report.passed = driver.report.steps.iter().all(|s| s.ok);
        let written = driver.report.write(&driver.report_path);
        self.driver_result = Some(written.and_then(|()| {
            check(
                driver.report.passed,
                format!("test driver report: {}", driver.report_path.display()),
            )
            .map(|_| ())
        }));
        self.perform_global_shutdown();
        event_loop.exit();
    }

    fn process_ipc_requests(&mut self, event_loop: &ActiveEventLoop) {
        let requests = self
            .ipc_server
            .as_ref()
            .map(SingleInstanceIpcServer::drain_requests)
            .unwrap_or_default();
        for req in requests {
            match self.window_manager.route_request(req) {
                WindowRouteDecision::OpenInExisting { window_id, request } => {
                    if let Some(&winit_id) = self.logical_to_winit.get(&window_id) {
                        if let Some(win) = self.windows.get_mut(&winit_id) {
                            let had_folder = !win.window.view.workspace.folders().is_empty();
                            apply_open_request(&mut win.window, &request);
                            if !had_folder && !win.window.view.workspace.folders().is_empty() {
                                win.window.restore_workspace_backups();
                                let _ = win.window.maybe_show_startup_trust_prompt();
                            }
                            let roots = win
                                .window
                                .view
                                .workspace
                                .folders()
                                .iter()
                                .map(|f| f.path.clone())
                                .collect();
                            self.window_manager.update_workspace_roots(window_id, roots);
                            self.window_manager.set_focused(window_id);
                            win.os_window.focus_window();
                            sync_native_window_state(win);
                            schedule_redraw_if_damaged(win);
                            continue;
                        }
                    }
                    self.create_window_for_request(event_loop, Some(&request));
                }
                WindowRouteDecision::OpenNewWindow(request) => {
                    self.create_window_for_request(event_loop, Some(&request));
                }
            }
        }
    }

    fn drain_window_spawn_or_close(&mut self, event_loop: &ActiveEventLoop) {
        let mut spawn_count = 0usize;
        let mut to_close = Vec::new();
        let mut quit = false;
        for (&wid, win) in &mut self.windows {
            if win.window.pending_quit_request {
                win.window.pending_quit_request = false;
                quit = true;
            }
            if win.window.pending_new_window_request {
                win.window.pending_new_window_request = false;
                spawn_count += 1;
            }
            if win.window.pending_window_close_request {
                win.window.pending_window_close_request = false;
                to_close.push(wid);
            }
        }
        for _ in 0..spawn_count {
            self.create_window_for_request(event_loop, None);
        }
        for wid in to_close {
            self.request_close_window(event_loop, wid);
        }
        if quit {
            self.request_quit(event_loop);
        }
        self.open_requested_folders();
    }

    /// Open the folders picked in a window. One that another window has open is focused
    /// there instead, as VS Code does.
    fn open_requested_folders(&mut self) {
        let requests: Vec<(WindowId, PathBuf)> = self
            .windows
            .iter_mut()
            .filter_map(|(&id, win)| Some((id, win.window.pending_open_folder_request.take()?)))
            .collect();
        for (id, path) in requests {
            let owner = self.windows.iter().find(|(&other, win)| {
                other != id
                    && win
                        .window
                        .view
                        .workspace
                        .folders()
                        .iter()
                        .any(|f| rustcode_platform::paths_equivalent(&f.path, &path))
            });
            if let Some((_, win)) = owner {
                win.os_window.set_minimized(false);
                win.os_window.focus_window();
                continue;
            }
            let Some(win) = self.windows.get_mut(&id) else {
                continue;
            };
            win.window.open_workspace(&path);
            win.window.restore_workspace_backups();
            let _ = win.window.maybe_show_startup_trust_prompt();
            let roots = win
                .window
                .view
                .workspace
                .folders()
                .iter()
                .map(|f| f.path.clone())
                .collect();
            self.window_manager
                .update_workspace_roots(win.logical_id, roots);
            after_user_action(win);
        }
    }

    /// Close a window the user asked to close, once its unsaved files are dealt with.
    fn request_close_window(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId) {
        let app_exiting = self.windows.len() <= 1;
        if let Some(win) = self.windows.get_mut(&window_id) {
            if !win.window.confirm_window_close(app_exiting, false) {
                show_close_prompt(win);
                return;
            }
        }
        self.close_window(event_loop, window_id);
    }

    /// Quit the application, once every window has dealt with its unsaved files.
    fn request_quit(&mut self, event_loop: &ActiveEventLoop) {
        for win in self.windows.values_mut() {
            if !win.window.confirm_window_close(true, true) {
                show_close_prompt(win);
                return;
            }
        }
        self.perform_global_shutdown();
        event_loop.exit();
    }
}

impl ApplicationHandler<DesktopWakeEvent> for DesktopApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(mut initial) = self.initial_window.take() {
            // Automated runs open exactly what they asked for.
            if self.smoke.is_none() && self.driver.is_none() {
                self.restore_into_blank_window(&mut initial);
            }
            initial.show_startup_editor();
            let restored = initial.backup_service.workspace_dir();
            if let Err(err) = self.spawn_os_window(event_loop, initial) {
                eprintln!("{err}");
                self.perform_global_shutdown();
                event_loop.exit();
                return;
            }
            if self.smoke.is_some() {
                smoke_trace("window created");
            }
            // Automated runs open exactly the window they asked for.
            if self.smoke.is_none() && self.driver.is_none() {
                self.reopen_backed_up_windows(event_loop, restored);
            }
        }

        #[cfg(target_os = "macos")]
        self.install_native_menu();

        if !self.ticker_started {
            self.ticker_started = true;
            let proxy = self.proxy.clone();
            self.runtime_loop.tokio_handle().spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_millis(50));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    interval.tick().await;
                    // One tick at a time: ticks slower than the interval would otherwise
                    // keep the event queue busy, and Windows only delivers paint messages
                    // to an empty queue.
                    if TICK_PENDING.swap(true, Ordering::AcqRel) {
                        continue;
                    }
                    if proxy.send_event(DesktopWakeEvent::RuntimeTick).is_err() {
                        break;
                    }
                }
            });
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: DesktopWakeEvent) {
        match event {
            DesktopWakeEvent::RuntimeTick => {
                let tick_started = Instant::now();
                for win in self.windows.values_mut() {
                    self.runtime_loop.tick(&mut win.window);
                    // A smoke run asks for frames from the tick as well as from painting.
                    if self.smoke.is_some() {
                        SMOKE_TICKS.fetch_add(1, Ordering::Relaxed);
                        win.request_redraw();
                    }
                    attach_webviews_to_window(
                        &mut win.window,
                        &win.os_window,
                        &mut win.attached_webviews,
                    );
                    win.minimized = win.os_window.is_minimized().unwrap_or(false)
                        || !win.bounds.is_finite_positive();
                    win.window.sync_webview_presentation(
                        win.bounds,
                        can_present_window(win),
                        false,
                    );
                    sync_native_window_state(win);
                    sync_ime_state(win);

                    let solid_cursor = win
                        .window
                        .config
                        .get::<String>("editor.cursorBlinking")
                        .is_some_and(|s| s.eq_ignore_ascii_case("solid"));
                    if solid_cursor {
                        if !win.caret_blink_on {
                            win.caret_blink_on = true;
                            win.window.view.set_caret_blink_visible(true);
                        }
                    } else if can_present_window(win) && win.window.view.has_blinking_caret() {
                        if win.last_caret_blink.elapsed() >= CARET_BLINK_INTERVAL {
                            win.last_caret_blink = Instant::now();
                            win.caret_blink_on = !win.caret_blink_on;
                            win.window.view.set_caret_blink_visible(win.caret_blink_on);
                        }
                    } else if !win.caret_blink_on {
                        win.caret_blink_on = true;
                        win.window.view.set_caret_blink_visible(true);
                    }

                    schedule_redraw_if_damaged(win);
                }
                self.process_ipc_requests(event_loop);
                self.drain_window_spawn_or_close(event_loop);
                self.drive_test(event_loop);
                if self.smoke.is_some() {
                    let ms = u32::try_from(tick_started.elapsed().as_millis()).unwrap_or(u32::MAX);
                    SMOKE_SLOWEST_TICK_MS.fetch_max(ms, Ordering::Relaxed);
                }
                TICK_PENDING.store(false, Ordering::Release);
            }
            DesktopWakeEvent::MenuCommand(command) => {
                if command == crate::native_menu::QUIT_COMMAND {
                    self.request_quit(event_loop);
                    return;
                }
                let target = self
                    .windows
                    .iter()
                    .find(|(_, win)| win.os_window.has_focus())
                    .or_else(|| self.windows.iter().next())
                    .map(|(id, _)| *id);
                if let Some(win) = target.and_then(|id| self.windows.get_mut(&id)) {
                    win.window.run_menu_command(&command);
                    after_user_action(win);
                }
            }
            DesktopWakeEvent::IpcOpenRequest => {
                self.process_ipc_requests(event_loop);
                self.drain_window_spawn_or_close(event_loop);
            }
            DesktopWakeEvent::AccessKit(ak_event) => {
                if let Some(win) = self.windows.get_mut(&ak_event.window_id) {
                    match ak_event.window_event {
                        accesskit_winit::WindowEvent::InitialTreeRequested => {
                            win.accesskit_active = true;
                            let bounds = if win.bounds.is_finite_positive() {
                                win.bounds
                            } else {
                                Rect::from_xywh(0.0, 0.0, 1280.0, 800.0)
                            };
                            let tree = win.window.accessibility_tree(bounds);
                            let update = win.accesskit_bridge.build_full_update(&tree);
                            win.accesskit_adapter.update_if_active(|| update);
                        }
                        accesskit_winit::WindowEvent::ActionRequested(req) => {
                            if let Some(action) = win.accesskit_bridge.map_action_request(&req) {
                                if win.window.dispatch_accessibility_action(action) {
                                    sync_ime_state(win);
                                    sync_native_window_state(win);
                                    schedule_redraw_if_damaged(win);
                                }
                            }
                        }
                        accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                            win.accesskit_active = false;
                            win.accesskit_bridge.reset_diff_state();
                        }
                    }
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.request_close_window(event_loop, window_id);
            return;
        }

        let Some(win) = self.windows.get_mut(&window_id) else {
            return;
        };
        let logical_id = win.logical_id;
        let mut focus_gained = false;
        let mut smoke_finished = false;
        let mut workspace_roots_changed = false;

        match event {
            WindowEvent::Resized(new_size) => {
                win.minimized = new_size.width == 0 || new_size.height == 0;
                if let Some(surface) = &mut win.surface {
                    surface.resize(new_size.width, new_size.height, win.scale_factor);
                }
                win.bounds =
                    safe_logical_bounds(new_size.width, new_size.height, win.scale_factor);
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);
                sync_native_window_state(win);
                update_normal_window_bounds(win);
                win.pending_scene = None;
                if can_present_window(win) {
                    win.request_redraw();
                }
            }
            WindowEvent::Moved(_) => {
                update_normal_window_bounds(win);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                win.scale_factor = sanitize_scale_factor(scale_factor as f32);
                let phys = win.os_window.inner_size();
                win.minimized = phys.width == 0 || phys.height == 0;
                if let Some(surface) = &mut win.surface {
                    surface.resize(phys.width, phys.height, win.scale_factor);
                }
                win.bounds = safe_logical_bounds(phys.width, phys.height, win.scale_factor);
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), true);
                sync_native_window_state(win);
                update_normal_window_bounds(win);
                win.pending_scene = None;
                if can_present_window(win) {
                    win.request_redraw();
                }
            }
            WindowEvent::Occluded(occluded) => {
                win.occluded = occluded;
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);
                if can_present_window(win) {
                    win.request_redraw();
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                let is_dark = matches!(theme, Theme::Dark);
                if win.window.apply_os_theme_changed(is_dark) {
                    schedule_redraw_if_damaged(win);
                }
            }
            WindowEvent::HoveredFile(path) => {
                if !win.hovered_drop_files.contains(&path) {
                    win.hovered_drop_files.push(path);
                }
                win.window.view.os_drop_overlay = Some(win.hovered_drop_files.len());
                schedule_redraw_if_damaged(win);
            }
            WindowEvent::HoveredFileCancelled => {
                win.hovered_drop_files.clear();
                win.window.view.os_drop_overlay = None;
                schedule_redraw_if_damaged(win);
            }
            WindowEvent::DroppedFile(path) => {
                win.hovered_drop_files.clear();
                win.window.view.os_drop_overlay = None;
                workspace_roots_changed = apply_dropped_path(win, &path);
            }
            WindowEvent::ModifiersChanged(mods) => {
                win.modifiers = translate_winit_modifiers(mods.state());
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let Some(input_ev) = translate_winit_key_event(
                    &event.logical_key,
                    Some(event.physical_key),
                    event.text.as_deref(),
                    event.state,
                    win.modifiers,
                ) {
                    deliver_input(win, &input_ev);
                }
            }
            WindowEvent::Ime(ime) => {
                if let Some(input_ev) = translate_winit_ime(&ime) {
                    reset_caret_blink(win);
                    win.window.dispatch_event(&input_ev, win.bounds);
                    sync_native_window_state(win);
                    sync_ime_state(win);
                    schedule_redraw_if_damaged(win);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = win.scale_factor as f64;
                win.cursor_pos = Point::new(
                    (position.x / scale) as f32,
                    (position.y / scale) as f32,
                );
                let move_ev = InputEvent::MouseMove(MouseMoveEvent {
                    position: win.cursor_pos,
                });
                win.window.dispatch_event(&move_ev, win.bounds);
                update_window_cursor(win);
                // The drag label moves with every event. Building the scene here would keep
                // the queue busy and starve painting, so leave it to the paint itself.
                if win.window.view.explorer.drag_state.as_ref().is_some_and(|d| d.active) {
                    win.pending_scene = None;
                    if can_present_window(win) {
                        win.request_redraw();
                    }
                } else {
                    schedule_redraw_if_damaged(win);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if win.last_cursor != CursorIcon::Default {
                    win.last_cursor = CursorIcon::Default;
                    win.os_window.set_cursor(CursorIcon::Default);
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: button @ (WinitMouseButton::Back | WinitMouseButton::Forward),
                ..
            } => {
                let command = if button == WinitMouseButton::Back {
                    "workbench.action.navigateBack"
                } else {
                    "workbench.action.navigateForward"
                };
                win.window.handle_builtin_command_effects(command);
                sync_native_window_state(win);
                schedule_redraw_if_damaged(win);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(btn) = translate_winit_mouse_button(button) {
                    let started_border_resize = state == ElementState::Pressed
                        && btn == MouseButton::Left
                        && !win.os_window.is_decorated()
                        && !win.os_window.is_maximized()
                        && win.os_window.fullscreen().is_none()
                        && !win.window.view.has_modal_overlay()
                        && if let Some(dir) =
                            hit_test_resize_border(win.cursor_pos, win.bounds, RESIZE_BORDER_PX)
                        {
                            let _ = win.os_window.drag_resize_window(dir);
                            true
                        } else {
                            false
                        };

                    if !started_border_resize {
                        reset_caret_blink(win);
                        let input_ev = match state {
                            ElementState::Pressed => {
                                let ts_ms = win.start_instant.elapsed().as_millis() as u64;
                                let count =
                                    win.click_tracker
                                        .register_click(btn, win.cursor_pos, ts_ms);
                                InputEvent::MouseDown(
                                    MouseEvent::new(win.cursor_pos, btn)
                                        .with_click_count(count)
                                        .with_modifiers(win.modifiers),
                                )
                            }
                            ElementState::Released => InputEvent::MouseUp(
                                MouseEvent::new(win.cursor_pos, btn).with_modifiers(win.modifiers),
                            ),
                        };
                        win.window.dispatch_event(&input_ev, win.bounds);
                        attach_webviews_to_window(
                            &mut win.window,
                            &win.os_window,
                            &mut win.attached_webviews,
                        );
                        win.window
                            .sync_webview_presentation(win.bounds, can_present_window(win), false);
                        sync_native_window_state(win);
                        sync_ime_state(win);
                        update_window_cursor(win);
                        schedule_redraw_if_damaged(win);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let line_h = win.window.font_metrics.line_height;
                let scroll_ev = translate_winit_mouse_wheel(
                    delta,
                    win.cursor_pos,
                    win.modifiers,
                    line_h,
                    win.scale_factor,
                );
                win.window.dispatch_event(&scroll_ev, win.bounds);
                update_window_cursor(win);
                schedule_redraw_if_damaged(win);
            }
            WindowEvent::Focused(true) => {
                focus_gained = true;
                win.window.view.title_bar.inactive = false;
                reset_caret_blink(win);
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);
                sync_ime_state(win);
                schedule_redraw_if_damaged(win);
            }
            WindowEvent::Focused(false) => {
                win.window.view.title_bar.inactive = true;
                self.runtime_loop.on_window_blur(&mut win.window);
                schedule_redraw_if_damaged(win);
            }
            WindowEvent::RedrawRequested => {
                let frame_start = Instant::now();
                attach_webviews_to_window(
                    &mut win.window,
                    &win.os_window,
                    &mut win.attached_webviews,
                );
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);

                if can_present_window(win) {
                    if win.surface.is_none()
                        || win
                            .surface
                            .as_mut()
                            .is_some_and(WgpuRenderSurface::take_needs_recreate)
                    {
                        recreate_window_surface(win);
                    }
                    if let Some(surface) = &mut win.surface {
                        let sz = surface.size();
                        if sz.width > 0.0 && sz.height > 0.0 {
                            let scene = win
                                .pending_scene
                                .take()
                                .unwrap_or_else(|| win.window.build_scene(sz));
                            let started = Instant::now();
                            surface.render_scene(&scene);
                            rustcode_workbench::window::report_slow("drawing", started);
                            if surface.take_needs_recreate() {
                                recreate_window_surface(win);
                                if let Some(recovered) = &mut win.surface {
                                    let r_sz = recovered.size();
                                    if r_sz.width > 0.0 && r_sz.height > 0.0 {
                                        let retry_scene = win.window.build_scene(r_sz);
                                        recovered.render_scene(&retry_scene);
                                        win.last_presented_scene = Some(retry_scene);
                                    }
                                }
                            } else {
                                win.last_presented_scene = Some(scene);
                            }
                        }
                    }
                }
                // Smooth scrolling: keep drawing until the view settles.
                if can_present_window(win) && win.window.advance_animations() {
                    win.pending_scene = None;
                    win.request_redraw();
                }
                if let Some(driver) = &mut self.driver {
                    driver.report.redraws += 1;
                    driver.max_frame = driver.max_frame.max(frame_start.elapsed());
                }
                if let Some(smoke) = &mut self.smoke {
                    smoke.frames_remaining = smoke.frames_remaining.saturating_sub(1);
                    smoke_trace(&format!("frame drawn, {} to go", smoke.frames_remaining));
                    if smoke.frames_remaining == 0 {
                        let result = capture_smoke_screenshot(win, &smoke.path);
                        smoke_trace(&format!("captured: {result:?}"));
                        self.smoke_result = Some(result);
                        smoke_finished = true;
                    } else {
                        win.request_redraw();
                    }
                }
            }
            _ => {}
        }

        if workspace_roots_changed {
            if let Some(w) = self.windows.get(&window_id) {
                let roots = w
                    .window
                    .view
                    .workspace
                    .folders()
                    .iter()
                    .map(|f| f.path.clone())
                    .collect();
                self.window_manager.update_workspace_roots(logical_id, roots);
            }
        }

        if smoke_finished {
            self.smoke = None;
            smoke_trace("shutting down");
            self.perform_global_shutdown();
            smoke_trace("leaving the event loop");
            event_loop.exit();
            return;
        }

        if focus_gained {
            self.window_manager.set_focused(logical_id);
        }
        self.drain_window_spawn_or_close(event_loop);
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.perform_global_shutdown();
    }
}

/// Run the desktop multi-window host with cross-platform single-instance IPC forwarding.
pub fn run_desktop_app(opts: CliOptions) -> Result<(), String> {
    if opts.smoke_screenshot.is_some() {
        smoke_trace("starting");
        std::thread::spawn(|| {
            std::thread::sleep(SMOKE_TIMEOUT);
            smoke_trace(&format!(
                "timed out after {} runtime ticks (slowest {} ms), giving up",
                SMOKE_TICKS.load(Ordering::Relaxed),
                SMOKE_SLOWEST_TICK_MS.load(Ordering::Relaxed)
            ));
            std::process::exit(3);
        });
    }
    let app_paths = AppPaths::resolve(
        opts.user_data_dir.as_deref(),
        opts.extensions_dir.as_deref(),
    );
    let request = OpenRequest::from_cli(&opts);
    let wake_slot: Arc<Mutex<Option<EventLoopProxy<DesktopWakeEvent>>>> = Arc::new(Mutex::new(None));
    let wake_cb_slot = Arc::clone(&wake_slot);
    let driver = match &opts.test_driver {
        Some(script) => {
            let text = std::fs::read_to_string(script)
                .map_err(|e| format!("Cannot read {}: {e}", script.display()))?;
            Some(DriverState {
                steps: parse_script(&text)?,
                next: 0,
                // Let the first frames and the workspace settle.
                wait_ticks: 10,
                idle: None,
                max_frame: Duration::ZERO,
                report: DriverReport::default(),
                report_path: report_path(script),
            })
        }
        None => None,
    };
    // A scripted run must render its own window, never forward to a running instance.
    let ipc_server = if opts.smoke_screenshot.is_some() || driver.is_some() {
        None
    } else {
        match SingleInstanceIpc::try_bind_or_forward(
            &app_paths.user_data_dir,
            &request,
            Some(Arc::new(move || {
                if let Some(proxy) = wake_cb_slot.lock().as_ref() {
                    let _ = proxy.send_event(DesktopWakeEvent::IpcOpenRequest);
                }
            })),
        ) {
            Ok(SingleInstanceBind::Forwarded) => return Ok(()),
            Ok(SingleInstanceBind::Leader(srv)) => Some(srv),
            Err(err) => {
                eprintln!("Warning: single-instance IPC disabled ({err})");
                None
            }
        }
    };

    let bootstrapped = bootstrap_app(&opts, true)?;
    if opts.smoke_screenshot.is_some() {
        smoke_trace("services started");
    }
    let event_loop = build_event_loop()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    *wake_slot.lock() = Some(proxy.clone());
    let mut app = DesktopApp::new(bootstrapped, proxy, ipc_server);
    app.driver = driver;
    app.smoke = opts.smoke_screenshot.clone().map(|path| SmokeCapture {
        path,
        frames_remaining: opts.smoke_frames.unwrap_or(DEFAULT_SMOKE_FRAMES).max(1),
    });
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Desktop event loop error: {e}"))?;
    if opts.smoke_screenshot.is_some() {
        smoke_trace("event loop returned");
        return app
            .smoke_result
            .take()
            .unwrap_or_else(|| Err("The window closed before a screenshot was captured".to_string()));
    }
    if opts.test_driver.is_some() {
        return app
            .driver_result
            .take()
            .unwrap_or_else(|| Err("The window closed before the test script ended".to_string()));
    }
    Ok(())
}

fn build_event_loop() -> Result<EventLoop<DesktopWakeEvent>, String> {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut builder = EventLoop::<DesktopWakeEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        // `native_menu` replaces winit's default menu.
        builder.with_default_menu(false);
    }
    builder
        .build()
        .map_err(|e| format!("Failed to create winit event loop: {e}"))
}

/// Run the native `winit` + `WgpuRenderSurface` desktop event loop from an already-bootstrapped app.
pub fn run_desktop_event_loop(bootstrapped: BootstrappedApp) -> Result<(), String> {
    let event_loop = build_event_loop()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let mut app = DesktopApp::new(bootstrapped, proxy, None);
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Desktop event loop error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_winit_key_and_modifiers_translation() {
        let mods = translate_winit_modifiers(
            ModifiersState::CONTROL | ModifiersState::SHIFT,
        );
        assert!(mods.ctrl);
        assert!(mods.shift);
        assert!(!mods.alt);
        assert!(!mods.meta);

        // Named keys (arrows, F1..F12, Enter, Escape, Backspace, Delete, Tab)
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::Enter), None, Modifiers::none()),
            Some(KeyCode::Enter)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::F12), None, Modifiers::none()),
            Some(KeyCode::F12)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::ArrowUp), None, Modifiers::none()),
            Some(KeyCode::ArrowUp)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::Delete), None, Modifiers::none()),
            Some(KeyCode::Delete)
        );

        // Ctrl+B control char fallback
        let ctrl_only = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        assert_eq!(
            winit_key_to_keycode(
                &Key::Character("\u{2}".into()),
                Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyB)),
                ctrl_only
            ),
            Some(KeyCode::Char('b'))
        );

        // KeyDown / KeyUp with IME-safe text suppression on Ctrl shortcuts
        let down = translate_winit_key_event(
            &Key::Character("a".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyA)),
            Some("a"),
            ElementState::Pressed,
            Modifiers::none(),
        )
        .unwrap();
        assert!(matches!(
            down,
            InputEvent::KeyDown(KeyEvent { key: KeyCode::Char('a'), text: Some(ref t), .. }) if t == "a"
        ));

        let ctrl_down = translate_winit_key_event(
            &Key::Character("a".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyA)),
            Some("\u{1}"),
            ElementState::Pressed,
            ctrl_only,
        )
        .unwrap();
        assert!(matches!(
            ctrl_down,
            InputEvent::KeyDown(KeyEvent { key: KeyCode::Char('a'), text: None, .. })
        ));

        let up = translate_winit_key_event(
            &Key::Named(NamedKey::Escape),
            None,
            None,
            ElementState::Released,
            Modifiers::none(),
        )
        .unwrap();
        assert!(matches!(
            up,
            InputEvent::KeyUp(KeyEvent { key: KeyCode::Escape, .. })
        ));
    }

    #[test]
    fn test_winit_ime_mouse_wheel_and_zero_resize_safety() {
        // IME Preedit & Commit
        assert_eq!(
            translate_winit_ime(&Ime::Preedit("nihao".to_string(), Some((0, 5)))),
            Some(InputEvent::ImePreedit {
                text: "nihao".to_string(),
                cursor: Some((0, 5)),
            })
        );
        assert_eq!(
            translate_winit_ime(&Ime::Commit("你好".to_string())),
            Some(InputEvent::ImeCommit("你好".to_string()))
        );
        assert_eq!(translate_winit_ime(&Ime::Enabled), Some(InputEvent::ImeEnabled));
        assert_eq!(translate_winit_ime(&Ime::Disabled), Some(InputEvent::ImeDisabled));

        // Mouse buttons + ClickTracker 1/2/3 detection
        assert_eq!(
            translate_winit_mouse_button(WinitMouseButton::Left),
            Some(MouseButton::Left)
        );
        assert_eq!(
            translate_winit_mouse_button(WinitMouseButton::Right),
            Some(MouseButton::Right)
        );
        assert_eq!(
            translate_winit_mouse_button(WinitMouseButton::Middle),
            Some(MouseButton::Middle)
        );
        assert_eq!(translate_winit_mouse_button(WinitMouseButton::Back), None);

        let mut tracker = ClickTracker::default();
        let pt = Point::new(40.0, 50.0);
        assert_eq!(tracker.register_click(MouseButton::Left, pt, 100), 1);
        assert_eq!(tracker.register_click(MouseButton::Left, pt, 250), 2);
        assert_eq!(tracker.register_click(MouseButton::Left, pt, 400), 3);

        // MouseWheel line delta & pixel delta (with scale_factor = 2.0)
        let line_scroll = translate_winit_mouse_wheel(
            MouseScrollDelta::LineDelta(0.0, -1.0),
            pt,
            Modifiers::none(),
            20.0,
            1.0,
        );
        assert!(matches!(
            line_scroll,
            InputEvent::ScrollWheel(ScrollEvent { delta_y, .. }) if (delta_y + 60.0).abs() < 1e-4
        ));

        let px_scroll = translate_winit_mouse_wheel(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(10.0, 20.0)),
            pt,
            Modifiers::none(),
            20.0,
            2.0,
        );
        assert!(matches!(
            px_scroll,
            InputEvent::ScrollWheel(ScrollEvent { delta_x, delta_y, .. })
                if (delta_x - 5.0).abs() < 1e-4 && (delta_y - 10.0).abs() < 1e-4
        ));

        // 0x0 minimized window size safety
        let zero_bounds = safe_logical_bounds(0, 0, 1.5);
        assert_eq!(zero_bounds.width(), 0.0);
        assert_eq!(zero_bounds.height(), 0.0);

        let hidpi_bounds = safe_logical_bounds(2560, 1600, 2.0);
        assert!((hidpi_bounds.width() - 1280.0).abs() < 1e-4);
        assert!((hidpi_bounds.height() - 800.0).abs() < 1e-4);
    }

    #[test]
    fn test_frameless_resize_border_hit_testing_and_cursor_mapping() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // Corners take precedence over edges
        assert_eq!(
            hit_test_resize_border(Point::new(2.0, 3.0), bounds, 6.0),
            Some(ResizeDirection::NorthWest)
        );
        assert_eq!(
            hit_test_resize_border(Point::new(1277.0, 2.0), bounds, 6.0),
            Some(ResizeDirection::NorthEast)
        );
        assert_eq!(
            hit_test_resize_border(Point::new(3.0, 798.0), bounds, 6.0),
            Some(ResizeDirection::SouthWest)
        );
        assert_eq!(
            hit_test_resize_border(Point::new(1278.0, 798.0), bounds, 6.0),
            Some(ResizeDirection::SouthEast)
        );

        // Edges
        assert_eq!(
            hit_test_resize_border(Point::new(2.0, 400.0), bounds, 6.0),
            Some(ResizeDirection::West)
        );
        assert_eq!(
            hit_test_resize_border(Point::new(1277.0, 400.0), bounds, 6.0),
            Some(ResizeDirection::East)
        );
        assert_eq!(
            hit_test_resize_border(Point::new(640.0, 2.0), bounds, 6.0),
            Some(ResizeDirection::North)
        );
        assert_eq!(
            hit_test_resize_border(Point::new(640.0, 797.0), bounds, 6.0),
            Some(ResizeDirection::South)
        );

        // Interior & outside
        assert_eq!(hit_test_resize_border(Point::new(640.0, 400.0), bounds, 6.0), None);
        assert_eq!(hit_test_resize_border(Point::new(-2.0, 400.0), bounds, 6.0), None);

        // CursorShape mapping
        assert_eq!(cursor_shape_to_winit(CursorShape::Text), CursorIcon::Text);
        assert_eq!(cursor_shape_to_winit(CursorShape::Pointer), CursorIcon::Pointer);
        assert_eq!(cursor_shape_to_winit(CursorShape::ColResize), CursorIcon::ColResize);
        assert_eq!(cursor_shape_to_winit(CursorShape::RowResize), CursorIcon::RowResize);
        assert_eq!(cursor_shape_to_winit(CursorShape::Grab), CursorIcon::Grab);
    }
}
