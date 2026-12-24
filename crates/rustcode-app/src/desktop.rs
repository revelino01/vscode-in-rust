//! Native desktop window & `winit` OS event loop (`#[cfg(feature = "desktop")]`).

use crate::cli::CliOptions;
use crate::multi_window::{
    is_code_workspace_file, OpenRequest, SingleInstanceBind, SingleInstanceIpc,
    SingleInstanceIpcServer, WindowManager, WindowRouteDecision,
};
use crate::native_menu::NativeMenuSyncTracker;
use crate::runtime::{
    apply_open_request, bootstrap_app, finalize_window_hot_exit, restore_workbench_state,
    save_workbench_state, workspace_storage_key, BootstrappedApp, RuntimeLoop,
};
use crate::test_driver::{
    key_event, parse_script, report_path, DriverReport, DriverStep, StepResult,
};
use crate::RustCodeContext;
use parking_lot::Mutex;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use rustcode_platform::accessibility::AccessKitBridge;
use rustcode_platform::backups::BackupService;
use rustcode_platform::startup_trace;
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::os_ux::{ClipboardBackend, FileDialogBackend};
use rustcode_platform::render::{
    compare_or_update_golden, sanitize_scale_factor, write_png_rgba, ClickTracker, CursorShape,
    EventResult, GlyphRun, GoldenOutcome, InputEvent, KeyCode, KeyEvent, MouseButton, MouseEvent,
    MouseMoveEvent, Point, Rect, RenderFrameStats, RenderSurface, Rgba, Scene, ScrollEvent,
    WgpuRenderSurface, DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
};
use rustcode_platform::storage::{
    load_window_state, sanitize_window_state, save_window_state, PersistedWindowState,
    StorageBackend, WindowRestoreMode,
};
use rustcode_platform::trust::WorkspaceTrustService;
use rustcode_workbench::titlebar::TitleBarStyle;
use rustcode_workbench::{
    ActivityBarLocation, AuxiliaryWindowBounds, AuxiliaryWindowEvent, AuxiliaryWindowId,
    WorkbenchWindow,
};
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
    RuntimeWake,
    IpcOpenRequest,
    AccessKit(accesskit_winit::Event),
    /// A command chosen in the native application menu.
    MenuCommand(String),
    /// An OS protocol URL (`rustcode://` or `rustcode-insiders://`, e.g. macOS AppleEvent `openURL`).
    #[allow(dead_code)]
    OpenUrl(String),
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
pub const CARET_BLINK_INTERVAL: Duration = Duration::from_millis(530);
const RUNTIME_COALESCE_DELAY: Duration = Duration::from_millis(50);

/// Returns `true` only when a window should actively blink its text caret.
/// Unfocused, minimized/occluded, non-editable, and `solid`-cursor windows never wake for blink.
pub const fn should_blink_caret(
    window_focused: bool,
    can_present: bool,
    has_blinking_caret: bool,
    solid_cursor: bool,
) -> bool {
    window_focused && can_present && has_blinking_caret && !solid_cursor
}

/// Computes the next caret-blink wakeup deadline, or `None` when blinking is inactive.
pub fn next_caret_blink_deadline(
    window_focused: bool,
    can_present: bool,
    has_blinking_caret: bool,
    solid_cursor: bool,
    last_blink: Instant,
) -> Option<Instant> {
    if should_blink_caret(window_focused, can_present, has_blinking_caret, solid_cursor) {
        Some(last_blink + CARET_BLINK_INTERVAL)
    } else {
        None
    }
}

/// Selects the event-loop `ControlFlow` for the next wait phase.
/// Never uses `ControlFlow::Poll`: sleeps indefinitely (`Wait`) when completely idle or awaiting
/// an OS paint, and wakes at the earliest genuine timer (`WaitUntil`) otherwise.
pub fn compute_idle_control_flow(
    any_redraw_pending: bool,
    next_caret_blink: Option<Instant>,
    next_runtime_tick: Option<Instant>,
    driver_deadline: Option<Instant>,
) -> ControlFlow {
    let mut earliest: Option<Instant> = None;
    for candidate in [next_caret_blink, next_runtime_tick, driver_deadline]
        .into_iter()
        .flatten()
    {
        earliest = Some(match earliest {
            Some(cur) => cur.min(candidate),
            None => candidate,
        });
    }
    if any_redraw_pending && earliest.is_none() {
        return ControlFlow::Wait;
    }
    match earliest {
        Some(deadline) => ControlFlow::WaitUntil(deadline),
        None => ControlFlow::Wait,
    }
}

/// Accumulated high-frequency scroll input coalesced within a single VSync frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoalescedScroll {
    pub position: Point,
    pub delta_x: f32,
    pub delta_y: f32,
    pub modifiers: Modifiers,
}

/// Coalesces high-frequency OS events (`CursorMoved`, `MouseWheel`, `Resized`) to at most
/// one dispatch per frame while preserving ordering before discrete events.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct InputCoalescer {
    pending_resize: Option<(u32, u32)>,
    pending_cursor_move: Option<Point>,
    pending_scroll: Option<CoalescedScroll>,
}

impl InputCoalescer {
    pub fn push_resize(&mut self, width: u32, height: u32) {
        self.pending_resize = Some((width, height));
    }

    pub fn push_cursor_move(&mut self, pos: Point) {
        self.pending_cursor_move = Some(pos);
    }

    /// Accumulates a scroll delta into the current frame. If `modifiers` changed from a queued
    /// scroll, returns the previous scroll so the caller can dispatch it immediately in order.
    pub fn push_scroll(
        &mut self,
        position: Point,
        delta_x: f32,
        delta_y: f32,
        modifiers: Modifiers,
    ) -> Option<CoalescedScroll> {
        if let Some(existing) = &mut self.pending_scroll {
            if existing.modifiers == modifiers {
                existing.position = position;
                existing.delta_x += delta_x;
                existing.delta_y += delta_y;
                return None;
            }
            let prev = *existing;
            *existing = CoalescedScroll {
                position,
                delta_x,
                delta_y,
                modifiers,
            };
            return Some(prev);
        }
        self.pending_scroll = Some(CoalescedScroll {
            position,
            delta_x,
            delta_y,
            modifiers,
        });
        None
    }

    pub fn take_resize(&mut self) -> Option<(u32, u32)> {
        self.pending_resize.take()
    }

    pub fn take_cursor_move(&mut self) -> Option<Point> {
        self.pending_cursor_move.take()
    }

    pub fn take_scroll(&mut self) -> Option<CoalescedScroll> {
        self.pending_scroll.take()
    }

    pub fn is_empty(&self) -> bool {
        self.pending_resize.is_none()
            && self.pending_cursor_move.is_none()
            && self.pending_scroll.is_none()
    }
}

/// Tracks window damage so `build_scene()` / GPU presentation only run when damaged,
/// never unconditionally re-dirtying on paint and issuing at most one redraw in flight.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DamageTracker {
    damaged: bool,
    redraw_requested: bool,
}

impl DamageTracker {
    pub const fn new() -> Self {
        Self {
            damaged: false,
            redraw_requested: false,
        }
    }

    pub fn mark_damaged(&mut self) {
        self.damaged = true;
    }

    pub const fn is_damaged(&self) -> bool {
        self.damaged
    }

    pub const fn is_redraw_requested(&self) -> bool {
        self.redraw_requested
    }

    /// Clears any stale in-flight redraw flag (e.g. when a window becomes occluded or minimized).
    pub fn reset_redraw_pending(&mut self) {
        self.redraw_requested = false;
    }

    /// Returns `true` when the caller should call `os_window.request_redraw()`.
    pub fn take_redraw_request(&mut self, can_present: bool) -> bool {
        if !can_present {
            self.redraw_requested = false;
            return false;
        }
        if !self.damaged || self.redraw_requested {
            return false;
        }
        self.redraw_requested = true;
        true
    }

    /// Called at the start of `WindowEvent::RedrawRequested`; clears damage without re-dirtying.
    pub fn begin_paint(&mut self) {
        self.damaged = false;
        self.redraw_requested = false;
    }
}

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

/// Map a `winit::keyboard::PhysicalKey` to its canonical VS Code / W3C UI Events physical
/// scan-code string (`"KeyA"`, `"Slash"`, `"BracketLeft"`, `"Numpad0"`, etc.) so layout-independent
/// `[KeyA]` keybindings and Keybindings UI Record-Keys work natively on desktop.
pub fn winit_physical_key_to_scan_code(physical_key: PhysicalKey) -> Option<&'static str> {
    let PhysicalKey::Code(code) = physical_key else {
        return None;
    };
    Some(match code {
        WinitPhysicalKeyCode::KeyA => "KeyA",
        WinitPhysicalKeyCode::KeyB => "KeyB",
        WinitPhysicalKeyCode::KeyC => "KeyC",
        WinitPhysicalKeyCode::KeyD => "KeyD",
        WinitPhysicalKeyCode::KeyE => "KeyE",
        WinitPhysicalKeyCode::KeyF => "KeyF",
        WinitPhysicalKeyCode::KeyG => "KeyG",
        WinitPhysicalKeyCode::KeyH => "KeyH",
        WinitPhysicalKeyCode::KeyI => "KeyI",
        WinitPhysicalKeyCode::KeyJ => "KeyJ",
        WinitPhysicalKeyCode::KeyK => "KeyK",
        WinitPhysicalKeyCode::KeyL => "KeyL",
        WinitPhysicalKeyCode::KeyM => "KeyM",
        WinitPhysicalKeyCode::KeyN => "KeyN",
        WinitPhysicalKeyCode::KeyO => "KeyO",
        WinitPhysicalKeyCode::KeyP => "KeyP",
        WinitPhysicalKeyCode::KeyQ => "KeyQ",
        WinitPhysicalKeyCode::KeyR => "KeyR",
        WinitPhysicalKeyCode::KeyS => "KeyS",
        WinitPhysicalKeyCode::KeyT => "KeyT",
        WinitPhysicalKeyCode::KeyU => "KeyU",
        WinitPhysicalKeyCode::KeyV => "KeyV",
        WinitPhysicalKeyCode::KeyW => "KeyW",
        WinitPhysicalKeyCode::KeyX => "KeyX",
        WinitPhysicalKeyCode::KeyY => "KeyY",
        WinitPhysicalKeyCode::KeyZ => "KeyZ",
        WinitPhysicalKeyCode::Digit0 => "Digit0",
        WinitPhysicalKeyCode::Digit1 => "Digit1",
        WinitPhysicalKeyCode::Digit2 => "Digit2",
        WinitPhysicalKeyCode::Digit3 => "Digit3",
        WinitPhysicalKeyCode::Digit4 => "Digit4",
        WinitPhysicalKeyCode::Digit5 => "Digit5",
        WinitPhysicalKeyCode::Digit6 => "Digit6",
        WinitPhysicalKeyCode::Digit7 => "Digit7",
        WinitPhysicalKeyCode::Digit8 => "Digit8",
        WinitPhysicalKeyCode::Digit9 => "Digit9",
        WinitPhysicalKeyCode::Slash => "Slash",
        WinitPhysicalKeyCode::Backslash => "Backslash",
        WinitPhysicalKeyCode::IntlBackslash => "IntlBackslash",
        WinitPhysicalKeyCode::IntlRo => "IntlRo",
        WinitPhysicalKeyCode::IntlYen => "IntlYen",
        WinitPhysicalKeyCode::Backquote => "Backquote",
        WinitPhysicalKeyCode::BracketLeft => "BracketLeft",
        WinitPhysicalKeyCode::BracketRight => "BracketRight",
        WinitPhysicalKeyCode::Semicolon => "Semicolon",
        WinitPhysicalKeyCode::Quote => "Quote",
        WinitPhysicalKeyCode::Comma => "Comma",
        WinitPhysicalKeyCode::Period => "Period",
        WinitPhysicalKeyCode::Minus => "Minus",
        WinitPhysicalKeyCode::Equal => "Equal",
        WinitPhysicalKeyCode::Space => "Space",
        WinitPhysicalKeyCode::Enter => "Enter",
        WinitPhysicalKeyCode::Tab => "Tab",
        WinitPhysicalKeyCode::Backspace => "Backspace",
        WinitPhysicalKeyCode::Escape => "Escape",
        WinitPhysicalKeyCode::ArrowUp => "ArrowUp",
        WinitPhysicalKeyCode::ArrowDown => "ArrowDown",
        WinitPhysicalKeyCode::ArrowLeft => "ArrowLeft",
        WinitPhysicalKeyCode::ArrowRight => "ArrowRight",
        WinitPhysicalKeyCode::Home => "Home",
        WinitPhysicalKeyCode::End => "End",
        WinitPhysicalKeyCode::PageUp => "PageUp",
        WinitPhysicalKeyCode::PageDown => "PageDown",
        WinitPhysicalKeyCode::Insert => "Insert",
        WinitPhysicalKeyCode::Delete => "Delete",
        WinitPhysicalKeyCode::F1 => "F1",
        WinitPhysicalKeyCode::F2 => "F2",
        WinitPhysicalKeyCode::F3 => "F3",
        WinitPhysicalKeyCode::F4 => "F4",
        WinitPhysicalKeyCode::F5 => "F5",
        WinitPhysicalKeyCode::F6 => "F6",
        WinitPhysicalKeyCode::F7 => "F7",
        WinitPhysicalKeyCode::F8 => "F8",
        WinitPhysicalKeyCode::F9 => "F9",
        WinitPhysicalKeyCode::F10 => "F10",
        WinitPhysicalKeyCode::F11 => "F11",
        WinitPhysicalKeyCode::F12 => "F12",
        WinitPhysicalKeyCode::F13 => "F13",
        WinitPhysicalKeyCode::F14 => "F14",
        WinitPhysicalKeyCode::F15 => "F15",
        WinitPhysicalKeyCode::F16 => "F16",
        WinitPhysicalKeyCode::F17 => "F17",
        WinitPhysicalKeyCode::F18 => "F18",
        WinitPhysicalKeyCode::F19 => "F19",
        WinitPhysicalKeyCode::F20 => "F20",
        WinitPhysicalKeyCode::F21 => "F21",
        WinitPhysicalKeyCode::F22 => "F22",
        WinitPhysicalKeyCode::F23 => "F23",
        WinitPhysicalKeyCode::F24 => "F24",
        WinitPhysicalKeyCode::Numpad0 => "Numpad0",
        WinitPhysicalKeyCode::Numpad1 => "Numpad1",
        WinitPhysicalKeyCode::Numpad2 => "Numpad2",
        WinitPhysicalKeyCode::Numpad3 => "Numpad3",
        WinitPhysicalKeyCode::Numpad4 => "Numpad4",
        WinitPhysicalKeyCode::Numpad5 => "Numpad5",
        WinitPhysicalKeyCode::Numpad6 => "Numpad6",
        WinitPhysicalKeyCode::Numpad7 => "Numpad7",
        WinitPhysicalKeyCode::Numpad8 => "Numpad8",
        WinitPhysicalKeyCode::Numpad9 => "Numpad9",
        WinitPhysicalKeyCode::NumpadAdd => "NumpadAdd",
        WinitPhysicalKeyCode::NumpadSubtract => "NumpadSubtract",
        WinitPhysicalKeyCode::NumpadMultiply => "NumpadMultiply",
        WinitPhysicalKeyCode::NumpadDivide => "NumpadDivide",
        WinitPhysicalKeyCode::NumpadDecimal => "NumpadDecimal",
        WinitPhysicalKeyCode::NumpadEnter => "NumpadEnter",
        WinitPhysicalKeyCode::NumpadEqual => "NumpadEqual",
        WinitPhysicalKeyCode::NumpadComma => "NumpadComma",
        WinitPhysicalKeyCode::CapsLock => "CapsLock",
        WinitPhysicalKeyCode::NumLock => "NumLock",
        WinitPhysicalKeyCode::ScrollLock => "ScrollLock",
        WinitPhysicalKeyCode::PrintScreen => "PrintScreen",
        WinitPhysicalKeyCode::Pause => "Pause",
        WinitPhysicalKeyCode::ContextMenu => "ContextMenu",
        _ => return None,
    })
}

/// Pure Zen Mode + explicit fullscreen state transition resolver.
/// Returns `Some(target_fullscreen)` ONLY when the OS window fullscreen state must change,
/// preventing double-toggles and redraw/resize spins while preserving pre-Zen OS fullscreen state.
pub fn resolve_fullscreen_transition(
    os_is_fullscreen: bool,
    pending_fullscreen_toggle: bool,
    zen_fullscreen_desired: bool,
    zen_fullscreen_active: &mut bool,
    pre_zen_fullscreen: &mut Option<bool>,
) -> Option<bool> {
    if zen_fullscreen_desired && !*zen_fullscreen_active {
        *zen_fullscreen_active = true;
        *pre_zen_fullscreen = Some(os_is_fullscreen);
        return (!os_is_fullscreen).then_some(true);
    }
    if !zen_fullscreen_desired && *zen_fullscreen_active {
        *zen_fullscreen_active = false;
        let restore_fs = pre_zen_fullscreen.take().unwrap_or(false);
        return (os_is_fullscreen != restore_fs).then_some(restore_fs);
    }
    if pending_fullscreen_toggle {
        return Some(!os_is_fullscreen);
    }
    None
}

/// Logical hit-test helper matching Windows 11 Snap Layouts `HTMAXBUTTON` behavior.
pub fn hit_test_maximize_button_rect(max_rect: Option<Rect>, client_pos: Point) -> bool {
    max_rect.is_some_and(|r| r.is_finite_positive() && r.contains(client_pos))
}

#[cfg(windows)]
mod windows_subclass {
    use super::DesktopWakeEvent;
    use parking_lot::Mutex;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use rustcode_platform::render::Rect;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsZoomed, PostMessageW, HTMAXBUTTON, SC_MAXIMIZE, SC_RESTORE, WM_COMMAND, WM_NCDESTROY,
        WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_SYSCOMMAND,
    };
    use winit::event_loop::EventLoopProxy;
    use winit::window::Window;

    const SUBCLASS_ID: usize = 0x5243_534E;

    #[link(name = "user32")]
    extern "system" {
        fn ScreenToClient(hwnd: HWND, lp_point: *mut POINT) -> i32;
    }

    pub(super) struct WindowsSubclassState {
        maximize_rect_physical: Option<(i32, i32, i32, i32)>,
        menu_commands: HashMap<u16, String>,
        proxy: EventLoopProxy<DesktopWakeEvent>,
    }

    pub(super) struct SubclassShared {
        state: Mutex<WindowsSubclassState>,
        nc_destroyed: AtomicBool,
    }

    pub(super) struct WindowsSubclassHandle {
        hwnd: HWND,
        shared: Arc<SubclassShared>,
        raw_ptr: *mut Arc<SubclassShared>,
    }

    pub(super) fn hwnd_from_window(window: &Window) -> Option<HWND> {
        let handle = window.window_handle().ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as HWND),
            _ => None,
        }
    }

    impl WindowsSubclassHandle {
        pub(super) fn install(
            window: &Window,
            proxy: EventLoopProxy<DesktopWakeEvent>,
        ) -> Option<Self> {
            let hwnd = hwnd_from_window(window)?;
            let shared = Arc::new(SubclassShared {
                state: Mutex::new(WindowsSubclassState {
                    maximize_rect_physical: None,
                    menu_commands: HashMap::new(),
                    proxy,
                }),
                nc_destroyed: AtomicBool::new(false),
            });
            let raw_ptr = Box::into_raw(Box::new(Arc::clone(&shared)));
            // SAFETY: `hwnd` is a live top-level Win32 window on this UI thread, `subclass_proc`
            // matches `SUBCLASSPROC`, and `raw_ptr` remains valid until removed in `WM_NCDESTROY`
            // or `Drop`.
            let ok = unsafe {
                SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, raw_ptr as usize)
            };
            if ok == 0 {
                // SAFETY: `SetWindowSubclass` did not take ownership of `raw_ptr`.
                unsafe {
                    drop(Box::from_raw(raw_ptr));
                }
                return None;
            }
            Some(Self {
                hwnd,
                shared,
                raw_ptr,
            })
        }

        pub(super) fn hwnd(&self) -> HWND {
            self.hwnd
        }

        pub(super) fn is_destroyed(&self) -> bool {
            self.shared.nc_destroyed.load(Ordering::Acquire)
        }

        pub(super) fn set_maximize_rect(&self, logical: Option<Rect>, scale_factor: f32) {
            let phys = logical
                .filter(|r| r.is_finite_positive())
                .map(|r| {
                    let s = scale_factor.max(0.5);
                    (
                        (r.min_x() * s).floor() as i32,
                        (r.min_y() * s).floor() as i32,
                        (r.max_x() * s).ceil() as i32,
                        (r.max_y() * s).ceil() as i32,
                    )
                });
            self.shared.state.lock().maximize_rect_physical = phys;
        }

        pub(super) fn set_menu_commands(&self, commands: HashMap<u16, String>) {
            self.shared.state.lock().menu_commands = commands;
        }
    }

    impl Drop for WindowsSubclassHandle {
        fn drop(&mut self) {
            if self.hwnd.is_null() || self.raw_ptr.is_null() {
                return;
            }
            if self.is_destroyed() {
                // `WM_NCDESTROY` already removed the subclass and reclaimed `self.raw_ptr`; do not
                // touch a dead or potentially OS-reused HWND.
                self.raw_ptr = std::ptr::null_mut();
                return;
            }
            // SAFETY: `self.hwnd` has not received `WM_NCDESTROY` on this UI thread, and removing
            // the subclass returns non-zero only if it was still installed.
            let removed =
                unsafe { RemoveWindowSubclass(self.hwnd, Some(subclass_proc), SUBCLASS_ID) };
            if removed != 0 {
                // SAFETY: `subclass_proc` can no longer be invoked with `self.raw_ptr`.
                unsafe {
                    drop(Box::from_raw(self.raw_ptr));
                }
            }
            self.raw_ptr = std::ptr::null_mut();
        }
    }

    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uid_subclass: usize,
        ref_data: usize,
    ) -> LRESULT {
        if msg == WM_NCDESTROY {
            if let Some(shared_arc) = (ref_data as *const Arc<SubclassShared>).as_ref() {
                shared_arc.nc_destroyed.store(true, Ordering::Release);
            }
            let removed = RemoveWindowSubclass(hwnd, Some(subclass_proc), uid_subclass);
            if removed != 0 && ref_data != 0 {
                // SAFETY: `ref_data` was allocated by `Box::into_raw` in `install` and removed once.
                drop(Box::from_raw(ref_data as *mut Arc<SubclassShared>));
            }
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }

        let Some(shared_arc) = (ref_data as *const Arc<SubclassShared>).as_ref() else {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        };

        match msg {
            WM_NCHITTEST => {
                let max_rect = shared_arc.state.lock().maximize_rect_physical;
                if let Some((left, top, right, bottom)) = max_rect {
                    let sx = (lparam as u32 & 0xffff) as i16 as i32;
                    let sy = ((lparam as u32 >> 16) & 0xffff) as i16 as i32;
                    let mut pt = POINT { x: sx, y: sy };
                    if ScreenToClient(hwnd, &mut pt) != 0
                        && pt.x >= left
                        && pt.x < right
                        && pt.y >= top
                        && pt.y < bottom
                    {
                        return HTMAXBUTTON as LRESULT;
                    }
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_NCLBUTTONDOWN if (wparam as u32) == HTMAXBUTTON => {
                // Suppress DefWindowProc's modal non-client tracking while keeping Windows 11
                // Snap Layouts flyout active on hover and clean click-to-maximize on release.
                0
            }
            WM_NCLBUTTONUP if (wparam as u32) == HTMAXBUTTON => {
                let cmd = if IsZoomed(hwnd) != 0 {
                    SC_RESTORE
                } else {
                    SC_MAXIMIZE
                };
                let _ = PostMessageW(hwnd, WM_SYSCOMMAND, cmd as WPARAM, 0);
                0
            }
            WM_COMMAND if ((wparam >> 16) & 0xffff) == 0 && lparam == 0 => {
                let numeric_id = (wparam & 0xffff) as u16;
                let maybe_send = {
                    let guard = shared_arc.state.lock();
                    guard
                        .menu_commands
                        .get(&numeric_id)
                        .cloned()
                        .map(|cmd| (guard.proxy.clone(), cmd))
                };
                if let Some((proxy, cmd)) = maybe_send {
                    let _ = proxy.send_event(DesktopWakeEvent::MenuCommand(cmd));
                    return 0;
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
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

/// Translate a `winit` keyboard event into `InputEvent::KeyDown` or `InputEvent::KeyUp`,
/// preserving AltGr (Windows/Linux: `Ctrl+Alt` producing printable text) and Option
/// (macOS: `Alt` producing printable text) while keeping standard shortcut chords intact.
pub fn translate_winit_key_event_for_platform(
    logical_key: &Key,
    physical_key: Option<PhysicalKey>,
    text: Option<&str>,
    state: ElementState,
    modifiers: Modifiers,
    is_macos: bool,
) -> Option<InputEvent> {
    if matches!(logical_key, Key::Dead(_)) {
        return None;
    }
    let printable_text = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
    let is_non_named_key = !matches!(logical_key, Key::Named(_));

    // Windows/Linux AltGr synthesizes `Ctrl+Alt` alongside a layout-produced printable char
    // (e.g. `@`, `€`, `[`, `]`, `{`, `}`, `\`, `|`, `~`, accented letters).
    let is_altgr_text = !is_macos
        && modifiers.ctrl
        && modifiers.alt
        && !modifiers.meta
        && is_non_named_key
        && printable_text.is_some();

    // macOS Option (`Alt` without `Ctrl`/`Cmd`) produces printable symbols & accented chars.
    let is_macos_option_text = is_macos
        && modifiers.alt
        && !modifiers.ctrl
        && !modifiers.meta
        && is_non_named_key
        && printable_text.is_some();

    let mut effective_modifiers = modifiers;
    if is_altgr_text {
        effective_modifiers.ctrl = false;
        effective_modifiers.alt = false;
    } else if is_macos_option_text {
        effective_modifiers.alt = false;
    }

    let key = if is_altgr_text || is_macos_option_text {
        printable_text
            .and_then(|t| t.chars().next())
            .map(KeyCode::Char)
            .or_else(|| winit_key_to_keycode(logical_key, physical_key, effective_modifiers))
    } else {
        winit_key_to_keycode(logical_key, physical_key, effective_modifiers)
    };
    // Text that arrives without a key behind it, such as Windows `VK_PACKET` input sent by
    // AutoHotkey, on-screen keyboards, dictation or remote-control tools (winit reports an
    // unidentified key with the `WM_CHAR` text), is typed like any other character.
    let key = match key {
        Some(key) => key,
        None if is_non_named_key && !modifiers.ctrl && !modifiers.alt && !modifiers.meta => {
            KeyCode::Char(printable_text?.chars().next()?)
        }
        None => return None,
    };

    let mut key_ev = KeyEvent::new(key, effective_modifiers);
    if is_altgr_text
        || is_macos_option_text
        || (!modifiers.ctrl && !modifiers.alt && !modifiers.meta)
    {
        key_ev.text = printable_text.map(str::to_string);
    } else {
        key_ev.text = None;
    }

    Some(match state {
        ElementState::Pressed => InputEvent::KeyDown(key_ev),
        ElementState::Released => InputEvent::KeyUp(key_ev),
    })
}

/// Translate a `winit` keyboard event into `InputEvent::KeyDown` or `InputEvent::KeyUp`.
pub fn translate_winit_key_event(
    logical_key: &Key,
    physical_key: Option<PhysicalKey>,
    text: Option<&str>,
    state: ElementState,
    modifiers: Modifiers,
) -> Option<InputEvent> {
    translate_winit_key_event_for_platform(
        logical_key,
        physical_key,
        text,
        state,
        modifiers,
        cfg!(target_os = "macos"),
    )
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
    if window.view.editor_area.webviews.is_empty()
        && window.view.editor_area.split_webviews.is_empty()
        && window.view.sidebar_webview_editors.is_empty()
        && window.view.simple_browsers.is_empty()
        && window.view.pdf_previews.is_empty()
    {
        if !attached.is_empty() {
            attached.clear();
        }
        return;
    }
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
    for (uri, sb) in &mut window.view.simple_browsers {
        let key = format!("simple-browser:{uri}");
        live_ids.insert(key.clone());
        if !attached.contains(&key) {
            if let Err(err) = sb.webview.upgrade_to_wry(Some(os_window)) {
                eprintln!("Warning: failed to attach Simple Browser WryWebviewBackend '{uri}': {err}");
            }
            attached.insert(key);
        }
    }
    for (uri, pdf) in &mut window.view.pdf_previews {
        let key = format!("pdf-preview:{uri}");
        live_ids.insert(key.clone());
        if !attached.contains(&key) {
            if let Err(err) = pdf.webview.upgrade_to_wry(Some(os_window)) {
                eprintln!("Warning: failed to attach PDF Preview WryWebviewBackend '{uri}': {err}");
            }
            attached.insert(key);
        }
    }
    attached.retain(|k| live_ids.contains(k));
}

type NormalWindowBounds = (Option<(i32, i32)>, u32, u32);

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
    focused: bool,
    last_cursor: CursorIcon,
    applied_title_bar_style: TitleBarStyle,
    last_os_title: String,
    last_dirty: bool,
    last_normal_bounds: Option<NormalWindowBounds>,
    hovered_drop_files: Vec<PathBuf>,
    caret_blink_on: bool,
    last_caret_blink: Instant,
    cached_solid_cursor: (u64, bool),
    zen_fullscreen_active: bool,
    pre_zen_fullscreen: Option<bool>,
    #[cfg(not(target_os = "macos"))]
    last_menu_sync_key: u64,
    #[cfg(not(target_os = "macos"))]
    native_menu_tracker: NativeMenuSyncTracker,
    editor_detach_snapshots: HashMap<String, EditorDetachSnapshot>,
    #[cfg(windows)]
    win_subclass: Option<windows_subclass::WindowsSubclassHandle>,
    #[cfg(windows)]
    win32_menu: Option<crate::native_menu::windows_menu::Win32NativeMenu>,
    damage: DamageTracker,
    coalescer: InputCoalescer,
    last_animation_frame: Option<Instant>,
    presented_swapchain_frames: u64,
    last_presented_stats: RenderFrameStats,
    last_presented_scene: Option<Scene>,
}

/// Lightweight cached buffer snapshot of a dirty or non-empty untitled editor captured right before
/// a command/event that may move the editor out of the main window (`keep_in_main == false`).
#[derive(Clone, Debug)]
struct EditorDetachSnapshot {
    text: String,
    position: rustcode_editor::Position,
    is_dirty: bool,
    buf_revision: u64,
}

#[cfg(windows)]
impl Drop for ManagedDesktopWindow {
    fn drop(&mut self) {
        // Detach the Win32 menu bar and remove the window subclass while `self.os_window` (and its
        // HWND) is still alive, before `os_window` drops and calls `DestroyWindow`. If Windows
        // already destroyed the HWND externally (firing `WM_NCDESTROY`), disarm `Win32NativeMenu`
        // without touching dead handles.
        if let Some(old_menu) = self.win32_menu.take() {
            match &self.win_subclass {
                Some(subclass) if subclass.is_destroyed() => {
                    old_menu.forget_destroyed_by_os();
                }
                Some(subclass) => {
                    // SAFETY: `self.os_window` is still alive and has not received `WM_NCDESTROY`.
                    unsafe {
                        old_menu.detach_and_destroy(subclass.hwnd());
                    }
                }
                None => {
                    drop(old_menu);
                }
            }
        }
        let _ = self.win_subclass.take();
    }
}

/// Floating / Auxiliary OS window hosting editor tabs moved out of a main workbench window.
struct ManagedAuxiliaryWindow {
    owner_window_id: WindowId,
    aux_id: AuxiliaryWindowId,
    os_window: Arc<Window>,
    surface: Option<WgpuRenderSurface>,
    host_window: WorkbenchWindow,
    scale_factor: f32,
    bounds: Rect,
    modifiers: Modifiers,
    cursor_pos: Point,
    click_tracker: ClickTracker,
    start_instant: Instant,
    occluded: bool,
    minimized: bool,
    focused: bool,
    last_cursor: CursorIcon,
    last_os_title: String,
    damage: DamageTracker,
    coalescer: InputCoalescer,
}

/// Emit incremental AccessKit tree updates whenever an assistive client is active.
/// Zero-cost no-op when no screen reader / accessibility client has activated the window.
fn sync_accessibility_tree(win: &mut ManagedDesktopWindow) {
    if !win.accesskit_active || !win.bounds.is_finite_positive() {
        return;
    }
    win.accesskit_bridge.set_scale_factor(win.scale_factor);
    let tree = win.window.accessibility_tree(win.bounds);
    if let Some(update) = win.accesskit_bridge.build_update(&tree) {
        win.accesskit_adapter.update_if_active(|| update);
    }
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

fn solid_cursor_for_window(win: &mut ManagedDesktopWindow) -> bool {
    let rev = win.window.config.revision();
    if win.cached_solid_cursor.0 != rev {
        let solid = win
            .window
            .config
            .get::<String>("editor.cursorBlinking")
            .is_some_and(|s| s.eq_ignore_ascii_case("solid"));
        win.cached_solid_cursor = (rev, solid);
    }
    win.cached_solid_cursor.1
}

fn reset_caret_blink(win: &mut ManagedDesktopWindow) {
    win.caret_blink_on = true;
    win.last_caret_blink = Instant::now();
    win.window.view.set_caret_blink_visible(true);
}

/// Logical-to-physical scale: the OS scale times `window.zoomLevel`, so zoom resizes the whole
/// UI (containers, icons and text) rather than the fonts alone.
fn zoomed_scale(os_scale: f64, window: &WorkbenchWindow) -> f32 {
    sanitize_scale_factor(os_scale as f32 * window.view.layout.zoom_factor())
}

/// Re-lays out the window when the zoom level changed since the last frame.
fn apply_zoom(win: &mut ManagedDesktopWindow) {
    let scale = zoomed_scale(win.os_window.scale_factor(), &win.window);
    if (scale - win.scale_factor).abs() < 1e-4 {
        return;
    }
    win.scale_factor = scale;
    win.accesskit_bridge.set_scale_factor(scale);
    let phys = win.os_window.inner_size();
    if let Some(surface) = &mut win.surface {
        surface.resize(phys.width, phys.height, scale);
    }
    win.bounds = safe_logical_bounds(phys.width, phys.height, scale);
    win.window
        .sync_webview_presentation(win.bounds, can_present_window(win), true);
    sync_native_window_state(win);
    sync_ime_state(win);
}

fn flush_coalesced_resize(win: &mut ManagedDesktopWindow) {
    let Some((width, height)) = win.coalescer.take_resize() else {
        return;
    };
    win.minimized = width == 0 || height == 0;
    if let Some(surface) = &mut win.surface {
        surface.resize(width, height, win.scale_factor);
    }
    win.bounds = safe_logical_bounds(width, height, win.scale_factor);
    win.window
        .sync_webview_presentation(win.bounds, can_present_window(win), false);
    sync_native_window_state(win);
    sync_ime_state(win);
    sync_accessibility_tree(win);
    update_normal_window_bounds(win);
    if can_present_window(win) {
        win.damage.mark_damaged();
    } else {
        win.damage.reset_redraw_pending();
    }
}

fn breadcrumbs_hover_snapshot(
    window: &WorkbenchWindow,
) -> (bool, usize, Vec<(usize, bool, usize)>) {
    let main_open = window.view.editor_area.breadcrumbs.picker.open;
    let main_sel = window.view.editor_area.breadcrumbs.picker.selected_index;
    let mut groups: Vec<(usize, bool, usize)> = window
        .view
        .editor_area
        .group_breadcrumbs
        .iter()
        .map(|(&gid, bar)| (gid, bar.picker.open, bar.picker.selected_index))
        .collect();
    groups.sort_unstable_by_key(|(gid, _, _)| *gid);
    (main_open, main_sel, groups)
}

fn dispatch_cursor_move(win: &mut ManagedDesktopWindow, pos: Point) -> bool {
    let tb_before = (
        win.window.view.title_bar.hovered_menu_index,
        win.window.view.title_bar.hovered_dropdown_index,
        win.window.view.title_bar.open_menu_index,
        win.window.view.title_bar.open_submenu_parent_index,
        win.window.view.title_bar.hovered_submenu_index,
    );
    let search_hover_before = win.window.view.search_view.hover_revision();
    let explorer_hover_before = (
        win.window.view.explorer.tree_hovered,
        win.window.view.explorer.hovered_drop_dir.clone(),
    );
    let status_bar_hover_before = (
        win.window
            .view
            .status_bar
            .context_menu
            .as_ref()
            .and_then(|m| m.hovered_index),
        win.window
            .view
            .status_bar
            .active_picker
            .as_ref()
            .map(|p| p.selected_index),
    );
    let breadcrumbs_hover_before = breadcrumbs_hover_snapshot(&win.window);
    let chrome_hover_before = win.window.view.hover_revision();

    let move_ev = InputEvent::MouseMove(MouseMoveEvent { position: pos });
    let res = win.window.dispatch_event(&move_ev, win.bounds);

    let tb_after = (
        win.window.view.title_bar.hovered_menu_index,
        win.window.view.title_bar.hovered_dropdown_index,
        win.window.view.title_bar.open_menu_index,
        win.window.view.title_bar.open_submenu_parent_index,
        win.window.view.title_bar.hovered_submenu_index,
    );
    let search_hover_after = win.window.view.search_view.hover_revision();
    let explorer_hover_after = (
        win.window.view.explorer.tree_hovered,
        win.window.view.explorer.hovered_drop_dir.clone(),
    );
    let status_bar_hover_after = (
        win.window
            .view
            .status_bar
            .context_menu
            .as_ref()
            .and_then(|m| m.hovered_index),
        win.window
            .view
            .status_bar
            .active_picker
            .as_ref()
            .map(|p| p.selected_index),
    );
    let breadcrumbs_hover_after = breadcrumbs_hover_snapshot(&win.window);
    update_window_cursor(win);

    let tb_changed = tb_before != tb_after;
    let search_hover_changed = search_hover_before != search_hover_after;
    let explorer_hover_changed = explorer_hover_before != explorer_hover_after;
    let status_bar_hover_changed = status_bar_hover_before != status_bar_hover_after;
    let breadcrumbs_hover_changed = breadcrumbs_hover_before != breadcrumbs_hover_after;
    let chrome_hover_changed = chrome_hover_before != win.window.view.hover_revision();
    let dragging = win.window.view.active_sash.is_some()
        || win
            .window
            .view
            .explorer
            .drag_state
            .as_ref()
            .is_some_and(|d| d.active)
        || win.window.view.search_view.is_dragging()
        || win.window.view.scm_view.is_dragging_input()
        || win.window.view.extensions_view.is_search_dragging()
        || win
            .window
            .view
            .editor_area
            .active_tab_drag
            .as_ref()
            .is_some_and(|d| d.active)
        || win.window.view.editor_area.active_sash_drag.is_some()
        || win.window.view.editor_area.is_minimap_or_sash_dragging();
    let tb_intercepted = win.window.view.layout.title_bar_visible
        && !dragging
        && (win.window.view.title_bar.is_dropdown_open()
            || (win.bounds.is_finite_positive()
                && win
                    .window
                    .view
                    .compute_regions(win.bounds)
                    .title_bar
                    .contains(pos)));

    if tb_changed
        || search_hover_changed
        || explorer_hover_changed
        || status_bar_hover_changed
        || breadcrumbs_hover_changed
        || chrome_hover_changed
        || dragging
        || (res == EventResult::Consumed && !tb_intercepted)
    {
        win.damage.mark_damaged();
    }

    win.window.has_active_background_work()
}

fn dispatch_scroll(win: &mut ManagedDesktopWindow, scroll: CoalescedScroll) -> bool {
    let scroll_ev = InputEvent::ScrollWheel(ScrollEvent {
        position: scroll.position,
        delta_x: scroll.delta_x,
        delta_y: scroll.delta_y,
        modifiers: scroll.modifiers,
    });
    let res = win.window.dispatch_event(&scroll_ev, win.bounds);
    update_window_cursor(win);
    if res == EventResult::Consumed || win.window.has_active_animations() {
        win.damage.mark_damaged();
    }
    win.window.has_active_background_work()
}

fn flush_coalesced_input(win: &mut ManagedDesktopWindow) -> bool {
    flush_coalesced_resize(win);
    let mut bg_active = false;
    if let Some(pos) = win.coalescer.take_cursor_move() {
        bg_active |= dispatch_cursor_move(win, pos);
    }
    if let Some(scroll) = win.coalescer.take_scroll() {
        bg_active |= dispatch_scroll(win, scroll);
    }
    bg_active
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

/// Compute a deterministic fingerprint key covering every live state input consumed by
/// `WorkbenchWindow::sync_title_bar_menus()` so native OS menus refresh whenever checkmarks,
/// editor toggles, layout visibility, keybindings, or recent workspaces change.
pub fn menu_sync_state_key(window: &WorkbenchWindow) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    window.config.revision().hash(&mut h);
    window.view.workspace.folders().len().hash(&mut h);
    for f in window.view.workspace.folders() {
        f.path.hash(&mut h);
    }
    let active_tab = window
        .view
        .editor_area
        .model
        .current_group_ref()
        .active_tab();
    active_tab.is_some().hash(&mut h);
    active_tab
        .map(|t| (t.uri.as_str(), t.is_dirty))
        .hash(&mut h);

    let active_editor = window.view.editor_area.active_editor();
    active_editor.is_some().hash(&mut h);
    let word_wrap = active_editor
        .map(|e| e.word_wrap != rustcode_editor::view::WordWrapMode::Off)
        .unwrap_or_else(|| {
            window
                .config
                .get::<String>("editor.wordWrap")
                .is_some_and(|w| !w.eq_ignore_ascii_case("off"))
        });
    let minimap_enabled = active_editor
        .map(|e| e.minimap_enabled)
        .unwrap_or_else(|| {
            window
                .config
                .get::<bool>("editor.minimap.enabled")
                .unwrap_or(true)
        });
    let sticky_scroll = active_editor
        .map(|e| e.sticky_scroll_enabled)
        .unwrap_or_else(|| {
            window
                .config
                .get::<bool>("editor.stickyScroll.enabled")
                .unwrap_or(true)
        });
    let breadcrumbs_enabled = window
        .config
        .get::<bool>("breadcrumbs.enabled")
        .unwrap_or(true);
    let auto_save_on = window.auto_save.config().mode != rustcode_editor::AutoSaveMode::Off;

    word_wrap.hash(&mut h);
    minimap_enabled.hash(&mut h);
    sticky_scroll.hash(&mut h);
    breadcrumbs_enabled.hash(&mut h);
    auto_save_on.hash(&mut h);

    window.is_fullscreen.hash(&mut h);
    window.zen_mode_fullscreen_desired().hash(&mut h);
    window.view.layout.zen_mode.hash(&mut h);
    window.view.layout.centered_layout.enabled.hash(&mut h);
    window.view.layout.sidebar_visible.hash(&mut h);
    window.view.layout.secondary_sidebar_visible.hash(&mut h);
    window.view.layout.panel_visible.hash(&mut h);
    window.view.layout.status_bar_visible.hash(&mut h);
    window.view.layout.activity_bar_visible.hash(&mut h);
    std::mem::discriminant(&window.view.layout.activity_bar_location).hash(&mut h);
    (window.title_bar_style() == TitleBarStyle::Native).hash(&mut h);
    // Greyed-out items (Run menu debug actions, Back/Forward, Split Terminal).
    window.menu_precondition_inputs().hash(&mut h);

    if let Ok(recent) = window.storage_backend.recent_workspaces() {
        recent.len().hash(&mut h);
        for path in &recent {
            path.hash(&mut h);
        }
    }

    let active_kb = window.keybindings.active_keybindings();
    active_kb.len().hash(&mut h);
    for (kb, _) in &active_kb {
        kb.command.hash(&mut h);
        kb.chord.to_display_string().hash(&mut h);
    }
    h.finish()
}

fn compute_menu_sync_state_key(win: &ManagedDesktopWindow) -> u64 {
    menu_sync_state_key(&win.window)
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

    let pending_fs = std::mem::take(&mut win.window.pending_window_fullscreen_toggle_request);
    let os_is_fs = win.os_window.fullscreen().is_some();
    let zen_fs_desired = win.window.zen_mode_fullscreen_desired();
    if let Some(target_fs) = resolve_fullscreen_transition(
        os_is_fs,
        pending_fs,
        zen_fs_desired,
        &mut win.zen_fullscreen_active,
        &mut win.pre_zen_fullscreen,
    ) {
        let next_fs = target_fs.then_some(Fullscreen::Borderless(None));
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

    // Update Windows 11 Snap Layouts maximize button hit-test rect (custom titlebar only).
    #[cfg(windows)]
    if let Some(subclass) = &win.win_subclass {
        let max_rect = if style == TitleBarStyle::Custom
            && !win.os_window.is_decorated()
            && win.os_window.fullscreen().is_none()
            && !win.window.view.has_modal_overlay()
            && win.window.view.title_bar.open_menu_index.is_none()
        {
            win.window.maximize_button_rect(win.bounds)
        } else {
            None
        };
        subclass.set_maximize_rect(max_rect, win.scale_factor);
    }

    // Synchronize dynamic top-level & native menus only when relevant state actually changed.
    // macOS drives its single app-wide menu bar via `DesktopApp::sync_native_menu`.
    #[cfg(not(target_os = "macos"))]
    {
        let menu_key = compute_menu_sync_state_key(win);
        if menu_key != win.last_menu_sync_key {
            win.last_menu_sync_key = menu_key;
            let model = crate::native_menu::menu_model_for_window(&mut win.window);

            #[cfg(windows)]
            {
                let want_win32_menu = style == TitleBarStyle::Native
                    && win.os_window.fullscreen().is_none()
                    && !win.window.view.layout.zen_mode;
                if win.native_menu_tracker.should_apply(want_win32_menu, &model) {
                    if let Some(subclass) = &win.win_subclass {
                        if !subclass.is_destroyed() {
                            let hwnd = subclass.hwnd();
                            if want_win32_menu {
                                // SAFETY: `hwnd` belongs to `win.os_window` on this UI thread and
                                // has not received `WM_NCDESTROY`.
                                if let Some(new_menu) = unsafe {
                                    crate::native_menu::windows_menu::Win32NativeMenu::attach(
                                        hwnd, &model,
                                    )
                                } {
                                    subclass.set_menu_commands(new_menu.commands().clone());
                                    win.win32_menu = Some(new_menu);
                                }
                            } else {
                                subclass.set_menu_commands(HashMap::new());
                                if let Some(old_menu) = win.win32_menu.take() {
                                    // SAFETY: Detaches and frees the previously attached menu bar.
                                    unsafe {
                                        old_menu.detach_and_destroy(hwnd);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            #[cfg(not(windows))]
            {
                let want_native_bar = style == TitleBarStyle::Native;
                let _ = win.native_menu_tracker.should_apply(want_native_bar, &model);
                if want_native_bar {
                    win.window.view.title_bar.show_window_controls = false;
                    win.window
                        .view
                        .layout
                        .mutate(|l| l.title_bar_visible = !l.zen_mode);
                } else {
                    win.window.view.title_bar.configure_for_standard_custom();
                }
            }
        }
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

/// Coalesces background-thread `DesktopWakeEvent::RuntimeWake` notifications.
static RUNTIME_WAKE_PENDING: AtomicBool = AtomicBool::new(false);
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

/// Live swapchain telemetry captured from the real desktop `WgpuRenderSurface`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainFrameReport {
    pub healthy: bool,
    pub physical_width: u32,
    pub physical_height: u32,
    pub presented_frames: u64,
    pub stats: RenderFrameStats,
}

/// Verify that the live desktop wgpu swapchain presented a healthy, non-empty frame and that
/// the captured RGBA image matches the live swapchain's scene output with non-flat pixels.
pub fn verify_live_swapchain_frame(
    live: SwapchainFrameReport,
    readback_stats: RenderFrameStats,
    rgba: &[u8],
) -> Result<(), String> {
    if !live.healthy {
        return Err("Desktop GPU swapchain surface is unhealthy or device was lost".to_string());
    }
    if live.physical_width == 0 || live.physical_height == 0 {
        return Err("Desktop swapchain has zero physical dimensions".to_string());
    }
    if live.presented_frames == 0 {
        return Err("Desktop swapchain never presented a frame".to_string());
    }
    if live.stats.draw_calls == 0 || live.stats.quad_count == 0 {
        return Err(format!(
            "Live desktop swapchain presented an empty frame (draw_calls={}, quads={})",
            live.stats.draw_calls, live.stats.quad_count
        ));
    }
    if live.stats.glyph_count == 0 {
        return Err("Live desktop swapchain presented zero rendered text glyphs".to_string());
    }
    if readback_stats.quad_count != live.stats.quad_count
        || readback_stats.shadow_count != live.stats.shadow_count
        || readback_stats.glyph_count != live.stats.glyph_count
    {
        return Err(format!(
            "Smoke capture diverged from live swapchain (live: q={} s={} g={}, readback: q={} s={} g={})",
            live.stats.quad_count,
            live.stats.shadow_count,
            live.stats.glyph_count,
            readback_stats.quad_count,
            readback_stats.shadow_count,
            readback_stats.glyph_count,
        ));
    }
    let expected_bytes = (live.physical_width as usize)
        .saturating_mul(live.physical_height as usize)
        .saturating_mul(4);
    if rgba.len() != expected_bytes || rgba.len() < 4 {
        return Err(format!(
            "Unexpected screenshot byte length {} (expected {})",
            rgba.len(),
            expected_bytes
        ));
    }
    let first = &rgba[..4];
    if rgba.as_chunks::<4>().0.iter().all(|px| px.as_slice() == first) {
        return Err("Screenshot is a single flat colour; nothing was drawn".to_string());
    }
    Ok(())
}

/// Verify the live desktop wgpu swapchain presented healthy non-empty frames and read back the
/// exact presented swapchain scene as `(physical_width, physical_height, rgba)`.
fn capture_verified_frame_rgba(
    win: &mut ManagedDesktopWindow,
) -> Result<(u32, u32, Vec<u8>), String> {
    // If called outside RedrawRequested (e.g. DriverStep::Screenshot / AssertGolden) or when UI
    // state changed since the last present, submit a fresh frame to the live desktop swapchain
    // first so we always verify and capture the up-to-date real swapchain path.
    if win.last_presented_scene.is_none() || win.damage.is_damaged() {
        if let Some(surface) = &mut win.surface {
            let sz = surface.size();
            if sz.width > 0.0 && sz.height > 0.0 {
                let scene = win.window.build_scene(sz);
                surface.render_scene(&scene);
                let stats = *surface.last_frame_stats();
                if surface.is_healthy()
                    && !surface.is_minimized()
                    && stats.draw_calls > 0
                    && stats.quad_count > 0
                {
                    win.presented_swapchain_frames += 1;
                    win.last_presented_stats = stats;
                    win.last_presented_scene = Some(scene);
                    win.damage.begin_paint();
                }
            }
        }
    }

    let Some(surface) = win.surface.as_ref() else {
        return Err("The desktop window has no GPU surface".to_string());
    };
    let (phys_w, phys_h) = surface.physical_size();
    let scale = surface.scale_factor();
    let live_report = SwapchainFrameReport {
        healthy: surface.is_healthy(),
        physical_width: phys_w,
        physical_height: phys_h,
        presented_frames: win.presented_swapchain_frames,
        stats: win.last_presented_stats,
    };
    let scene = win
        .last_presented_scene
        .as_ref()
        .ok_or_else(|| "No presented desktop swapchain scene available to capture".to_string())?;

    let mut readback = WgpuRenderSurface::new_headless(phys_w, phys_h, scale)?;
    readback.render_scene(scene);
    let readback_stats = *readback.last_frame_stats();
    let rgba = readback.read_rgba()?;
    verify_live_swapchain_frame(live_report, readback_stats, &rgba)?;

    smoke_trace(&format!(
        "swapchain verified: {}x{} @{}x, frames={}, quads={}, glyphs={}, draws={}",
        phys_w,
        phys_h,
        scale,
        live_report.presented_frames,
        live_report.stats.quad_count,
        live_report.stats.glyph_count,
        live_report.stats.draw_calls
    ));

    Ok((phys_w, phys_h, rgba))
}

/// Verify the live desktop wgpu swapchain presented healthy non-empty frames and save the
/// exact presented swapchain scene as a PNG after confirming readback parity.
fn capture_smoke_screenshot(win: &mut ManagedDesktopWindow, path: &Path) -> Result<(), String> {
    let (phys_w, phys_h, rgba) = capture_verified_frame_rgba(win)?;
    write_png_rgba(path, phys_w, phys_h, &rgba)
}

fn env_flag_enabled(var: &str) -> bool {
    std::env::var(var).ok().is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

fn resolve_goldens_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTCODE_GOLDENS_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(candidate) = std::env::current_dir()
        .ok()
        .map(|cwd| cwd.join("tests").join("goldens"))
        .filter(|p| p.is_dir())
    {
        return candidate;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("goldens")
}

fn golden_file_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(format!("Invalid golden name '{name}'"));
    }
    if trimmed.ends_with(".png") {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("{trimmed}.png"))
    }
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
    deliver_input_with_scan_code(win, event, None);
}

fn should_capture_detach_snapshot(win: &ManagedDesktopWindow, event: &InputEvent) -> bool {
    match event {
        InputEvent::MouseDown(_) | InputEvent::MouseUp(_) => true,
        InputEvent::KeyDown(k) => {
            k.modifiers.ctrl
                || k.modifiers.alt
                || k.modifiers.meta
                || matches!(
                    k.key,
                    KeyCode::Enter
                        | KeyCode::F1
                        | KeyCode::F2
                        | KeyCode::F3
                        | KeyCode::F4
                        | KeyCode::F5
                        | KeyCode::F6
                        | KeyCode::F7
                        | KeyCode::F8
                        | KeyCode::F9
                        | KeyCode::F10
                        | KeyCode::F11
                        | KeyCode::F12
                )
                || win.window.view.has_modal_overlay()
                || !win.window.keybindings.pending_chord_sequence().is_empty()
        }
        _ => false,
    }
}

fn capture_active_editor_detach_snapshot(win: &mut ManagedDesktopWindow) {
    let Some(tab) = win
        .window
        .view
        .editor_area
        .model
        .current_group_ref()
        .active_tab()
    else {
        return;
    };
    let uri = tab.uri.clone();
    let tab_dirty = tab.is_dirty;
    let Some(ed) = win.window.view.editor_area.active_editor() else {
        return;
    };
    if ed.is_large_file() {
        return;
    }
    let is_file = rustcode_platform::is_file_uri(&uri);
    let is_dirty = ed.is_dirty() || tab_dirty;
    let (buf_rev, buf_non_empty) = {
        let buf = ed.buffer.read();
        (buf.revision(), !buf.is_empty())
    };
    if is_dirty || (!is_file && buf_non_empty) {
        if let Some(existing) = win.editor_detach_snapshots.get_mut(&uri) {
            if existing.buf_revision == buf_rev && existing.is_dirty == is_dirty {
                existing.position = ed.primary_position();
                return;
            }
        }
        if win.editor_detach_snapshots.len() >= 16
            && !win.editor_detach_snapshots.contains_key(&uri)
        {
            let area = &win.window.view.editor_area;
            win.editor_detach_snapshots
                .retain(|u, _| area.any_editor_for_uri(u).is_some());
        }
        win.editor_detach_snapshots.insert(
            uri,
            EditorDetachSnapshot {
                text: ed.text(),
                position: ed.primary_position(),
                is_dirty,
                buf_revision: buf_rev,
            },
        );
    } else {
        win.editor_detach_snapshots.remove(&uri);
    }
}

fn resolve_owner_editor_snapshot(
    owner: &mut ManagedDesktopWindow,
    uri: &str,
) -> Option<(String, rustcode_editor::Position, bool)> {
    let is_file = rustcode_platform::is_file_uri(uri);
    if let Some(src_ed) = owner.window.view.editor_area.any_editor_for_uri(uri) {
        if !src_ed.is_large_file() {
            let is_dirty = src_ed.is_dirty();
            let non_empty_untitled = !is_file && !src_ed.buffer.read().is_empty();
            if is_dirty || non_empty_untitled {
                owner.editor_detach_snapshots.remove(uri);
                return Some((src_ed.text(), src_ed.primary_position(), is_dirty));
            }
        }
        owner.editor_detach_snapshots.remove(uri);
        return None;
    }
    owner
        .editor_detach_snapshots
        .remove(uri)
        .map(|snap| (snap.text, snap.position, snap.is_dirty))
}

fn apply_snapshot_to_editor_area(
    editor_area: &mut rustcode_workbench::editor_area::EditorAreaView,
    uri: &str,
    text: &str,
    position: rustcode_editor::Position,
    is_dirty: bool,
) {
    editor_area.for_each_editor_for_uri_mut(uri, |ed| {
        *ed.buffer.write() = rustcode_editor::PieceTable::from_str(text);
        if let Some(sh) = ed.syntax_highlighter.lock().as_mut() {
            sh.invalidate_all();
        }
        if let Some(doc) = &ed.document {
            let mut d = doc.write();
            d.version_id = d.version_id.wrapping_add(1);
            d.is_dirty = is_dirty;
        }
        ed.set_primary_position(position);
    });
    if is_dirty {
        editor_area.sync_dirty_states();
    }
}

/// Collect dirty and non-empty untitled editor buffer snapshots across both primary `editors` and
/// `split_editors` of an editor area (deduplicated by URI, preferring dirty copies).
fn collect_editor_area_snapshots(
    editor_area: &rustcode_workbench::editor_area::EditorAreaView,
) -> Vec<(String, String, rustcode_editor::Position, bool)> {
    let mut by_uri: HashMap<String, (String, rustcode_editor::Position, bool)> = HashMap::new();
    let mut consider = |uri: &str, ed: &rustcode_editor::EditorView| {
        if ed.is_large_file() {
            return;
        }
        let is_file = rustcode_platform::is_file_uri(uri);
        let is_dirty = ed.is_dirty();
        let non_empty_untitled = !is_file && !ed.buffer.read().is_empty();
        if !is_dirty && !non_empty_untitled {
            return;
        }
        let replace = match by_uri.get(uri) {
            None => true,
            Some((_, _, existing_dirty)) => !*existing_dirty && is_dirty,
        };
        if replace {
            by_uri.insert(
                uri.to_string(),
                (ed.text(), ed.primary_position(), is_dirty),
            );
        }
    };

    for (uri, ed) in &editor_area.editors {
        consider(uri, ed);
    }
    for ((_, uri), ed) in &editor_area.split_editors {
        consider(uri, ed);
    }
    by_uri
        .into_iter()
        .map(|(uri, (text, pos, is_dirty))| (uri, text, pos, is_dirty))
        .collect()
}

fn deliver_input_with_scan_code(
    win: &mut ManagedDesktopWindow,
    event: &InputEvent,
    scan_code: Option<&str>,
) {
    if should_capture_detach_snapshot(win, event) {
        capture_active_editor_detach_snapshot(win);
    }
    reset_caret_blink(win);
    win.window
        .dispatch_event_with_scan_code(event, scan_code, win.bounds);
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
    sync_accessibility_tree(win);
    win.damage.mark_damaged();
}

/// Open a dropped file, `.code-workspace`, or folder. Returns `true` when workspace roots changed.
fn apply_dropped_path(win: &mut ManagedDesktopWindow, path: &Path) -> bool {
    // Tells a drop that never arrived (e.g. blocked by Windows) from one that failed.
    eprintln!(
        "drop: received a {}",
        if is_code_workspace_file(path) {
            "workspace file"
        } else if path.is_dir() {
            "folder"
        } else {
            "file"
        }
    );
    let mut roots_changed = false;
    if is_code_workspace_file(path) {
        match win.window.open_workspace_file(path) {
            Ok(_) => roots_changed = true,
            Err(err) => {
                win.window.view.notifications.push_builtin_info(
                    "builtin:openWorkspace",
                    &format!("Failed to open workspace '{}': {err}", path.display()),
                    &[],
                );
            }
        }
    } else if path.is_dir() {
        if win.window.view.workspace.folders().is_empty() {
            win.window.request_open_folder(path);
        } else {
            let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
            let _ = win.window.add_folder_to_workspace(&cleaned, None);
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
            let _ = dispatch_cursor_move(win, win.cursor_pos);
            done
        }
        DriverStep::Scroll { x, y, dy } => {
            let _ = dispatch_scroll(
                win,
                CoalescedScroll {
                    position: Point::new(*x, *y),
                    delta_x: 0.0,
                    delta_y: *dy,
                    modifiers: Modifiers::none(),
                },
            );
            done
        }
        DriverStep::Command(command) => {
            capture_active_editor_detach_snapshot(win);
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
            // Force a fresh live swapchain frame reflecting the latest driver state.
            win.last_presented_scene = None;
            capture_smoke_screenshot(win, &path)?;
            Ok(path.display().to_string())
        }
        DriverStep::AssertGolden {
            name,
            max_diff_fraction,
        } => {
            let file_name = golden_file_name(name)?;
            let golden_path = resolve_goldens_root()
                .join(std::env::consts::OS)
                .join(&file_name);
            let actual_path = driver.report_path.with_file_name(&file_name);
            // Force a fresh live swapchain frame reflecting the latest driver state.
            win.last_presented_scene = None;
            let (phys_w, phys_h, rgba) = capture_verified_frame_rgba(win)?;
            let update_golden = env_flag_enabled("RUSTCODE_UPDATE_GOLDENS");
            let require_golden = env_flag_enabled("RUSTCODE_REQUIRE_GOLDENS");
            match compare_or_update_golden(
                &golden_path,
                &actual_path,
                phys_w,
                phys_h,
                &rgba,
                DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
                *max_diff_fraction,
                update_golden,
                require_golden,
            )? {
                GoldenOutcome::Updated => Ok(format!("updated golden {}", golden_path.display())),
                GoldenOutcome::Recorded => Ok(format!(
                    "no golden {}; recorded actual {}",
                    golden_path.display(),
                    actual_path.display()
                )),
                GoldenOutcome::Matched { diff_fraction } => Ok(format!(
                    "matched golden {} ({:.3}% diff <= {:.3}%)",
                    golden_path.display(),
                    diff_fraction * 100.0,
                    max_diff_fraction * 100.0
                )),
            }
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
    /// Floating / auxiliary editor OS windows detached from main workbench windows.
    auxiliary_windows: HashMap<WindowId, ManagedAuxiliaryWindow>,
    aux_id_to_winit: HashMap<(WindowId, AuxiliaryWindowId), WindowId>,
    window_manager: WindowManager,
    ipc_server: Option<SingleInstanceIpcServer>,
    proxy: EventLoopProxy<DesktopWakeEvent>,
    wake_installed: bool,
    runtime_tick_requested: bool,
    schedule_dirty: bool,
    next_runtime_tick: Option<Instant>,
    runtime_shutdown_done: bool,
    smoke: Option<SmokeCapture>,
    smoke_result: Option<Result<(), String>>,
    driver: Option<DriverState>,
    driver_result: Option<Result<(), String>>,
    /// The application menu; it must outlive the event loop.
    #[cfg(target_os = "macos")]
    native_menu: Option<muda::Menu>,
    #[cfg(target_os = "macos")]
    macos_menu_tracker: NativeMenuSyncTracker,
    #[cfg(target_os = "macos")]
    last_macos_menu_window: Option<(WindowId, u64)>,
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
            auxiliary_windows: HashMap::new(),
            aux_id_to_winit: HashMap::new(),
            window_manager: WindowManager::new(),
            ipc_server,
            proxy,
            wake_installed: false,
            runtime_tick_requested: true,
            schedule_dirty: false,
            next_runtime_tick: None,
            runtime_shutdown_done: false,
            smoke: None,
            smoke_result: None,
            driver: None,
            driver_result: None,
            #[cfg(target_os = "macos")]
            native_menu: None,
            #[cfg(target_os = "macos")]
            macos_menu_tracker: NativeMenuSyncTracker::new(),
            #[cfg(target_os = "macos")]
            last_macos_menu_window: None,
        }
    }

    #[cfg(target_os = "macos")]
    fn sync_native_menu(&mut self) {
        let target_id = self
            .windows
            .iter()
            .find(|(_, w)| w.focused || w.os_window.has_focus())
            .or_else(|| self.windows.iter().next())
            .map(|(&id, _)| id);
        let Some(target_id) = target_id else {
            return;
        };
        let state_key = self
            .windows
            .get(&target_id)
            .map(compute_menu_sync_state_key)
            .unwrap_or(0);
        if self.native_menu.is_some()
            && self.last_macos_menu_window == Some((target_id, state_key))
        {
            return;
        }
        self.last_macos_menu_window = Some((target_id, state_key));
        let Some(win) = self.windows.get_mut(&target_id) else {
            return;
        };
        let model = crate::native_menu::menu_model_for_window(&mut win.window);
        if !self.macos_menu_tracker.should_apply(true, &model) && self.native_menu.is_some() {
            return;
        }
        let proxy = self.proxy.clone();
        match crate::native_menu::install(&model, move |command| {
            let _ = proxy.send_event(DesktopWakeEvent::MenuCommand(command));
        }) {
            Ok(menu) => self.native_menu = Some(menu),
            Err(err) => eprintln!("Warning: could not create the application menu: {err}"),
        }
    }

    fn make_wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let proxy = self.proxy.clone();
        Arc::new(move || {
            if !RUNTIME_WAKE_PENDING.swap(true, Ordering::AcqRel) {
                let _ = proxy.send_event(DesktopWakeEvent::RuntimeWake);
            }
        })
    }

    fn spawn_os_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        mut wb_window: WorkbenchWindow,
    ) -> Result<WindowId, String> {
        wb_window.background_git = true;
        wb_window.confirm_dirty_close = true;
        if !wb_window.view.terminal_panel.manager.has_default_pty_spawner() {
            wb_window
                .view
                .terminal_panel
                .manager
                .set_default_pty_spawner(Some(Arc::new(
                    rustcode_terminal::LocalPtySpawner::new().with_shell_integration(
                        rustcode_terminal::ShellIntegrationConfig::default(),
                    ),
                )));
        }
        wb_window.task_runner.use_pty_terminal_launcher();
        wb_window.set_pty_enabled(true);
        crate::crash_recovery::register_crash_backup_service(&wb_window.backup_service);
        self.context.set_active_window(&wb_window);
        self.runtime_loop.set_active_window(&wb_window);
        wb_window.set_wake_callback(self.make_wake_callback());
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
        startup_trace::mark("OS window created");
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
        let initial_focused = created.has_focus();
        let initial_zen_fs = wb_window.zen_mode_fullscreen_desired();
        #[cfg(windows)]
        let win_subclass = windows_subclass::WindowsSubclassHandle::install(
            &created,
            self.proxy.clone(),
        );
        let mut initial_damage = DamageTracker::new();
        initial_damage.mark_damaged();
        let mut managed = ManagedDesktopWindow {
            logical_id,
            window: wb_window,
            os_window: created,
            surface,
            accesskit_adapter,
            accesskit_bridge: AccessKitBridge::new().with_scale_factor(scale),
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
            focused: initial_focused,
            last_cursor: CursorIcon::Default,
            applied_title_bar_style: title_bar_style,
            last_os_title: synced_title,
            last_dirty: initial_dirty,
            last_normal_bounds: initial_normal_bounds,
            hovered_drop_files: Vec::new(),
            caret_blink_on: true,
            last_caret_blink: Instant::now(),
            cached_solid_cursor: (u64::MAX, false),
            zen_fullscreen_active: initial_zen_fs,
            pre_zen_fullscreen: initial_zen_fs.then_some(false),
            #[cfg(not(target_os = "macos"))]
            last_menu_sync_key: u64::MAX,
            #[cfg(not(target_os = "macos"))]
            native_menu_tracker: NativeMenuSyncTracker::new(),
            editor_detach_snapshots: HashMap::new(),
            #[cfg(windows)]
            win_subclass,
            #[cfg(windows)]
            win32_menu: None,
            damage: initial_damage,
            coalescer: InputCoalescer::default(),
            last_animation_frame: None,
            presented_swapchain_frames: 0,
            last_presented_stats: RenderFrameStats::default(),
            last_presented_scene: None,
        };
        sync_native_window_state(&mut managed);
        sync_ime_state(&mut managed);
        self.windows.insert(winit_id, managed);
        self.schedule_dirty = true;
        Ok(winit_id)
    }

    /// A window beside the first one, wired up with an isolated `LanguageFeatureBridge` /
    /// extension host, isolated trust, backups, settings/keybindings/argv persistence paths,
    /// and real local PTY support with extension `environmentVariableCollection` mutations.
    fn new_secondary_window(&mut self) -> WorkbenchWindow {
        let mut window = self
            .context
            .create_isolated_window()
            .with_storage_backend(Arc::clone(&self.storage_backend))
            .with_clipboard_backend(Arc::clone(&self.clipboard_backend))
            .with_file_dialog_backend(Arc::clone(&self.file_dialog_backend))
            .with_backup_service(Arc::new(BackupService::in_memory()))
            .with_pty_enabled(true);
        if let Some(app_paths) = &self.runtime_loop.app_paths {
            window = window
                .with_argv_path(app_paths.argv_file())
                .with_user_settings_path(app_paths.settings_file.clone())
                .with_user_keybindings_path(app_paths.keybindings_file.clone());
            let _ = window.load_user_snippets_from_dir(&app_paths.user_data_dir.join("snippets"));
            window.set_local_history_root(app_paths.user_data_dir.join("History"));
            if let Some(bridge) = &window.language_bridge {
                crate::runtime::configure_window_ext_host_bridge(
                    bridge,
                    app_paths,
                    None,
                    &self.storage_backend,
                    &self.clipboard_backend,
                    true,
                );
            }
        }
        window.view.terminal_panel.set_default_pty_spawner(Some(Arc::new(
            rustcode_terminal::LocalPtySpawner::new()
                .with_shell_integration(rustcode_terminal::ShellIntegrationConfig::default()),
        )));
        window.task_runner.use_pty_terminal_launcher();
        if let Some(paths) = &self.runtime_loop.app_paths {
            window.set_webview_state_path(Some(paths.user_data_dir.join("webview-state.json")));
            let _ = window.configure_terminal_session_store(
                paths.user_data_dir.join("terminal-sessions.json"),
                false,
            );
        }
        self.runtime_loop.register_contributed_command_stubs(&mut window);
        // Before any folder opens: without it every folder counts as trusted.
        window.set_trust_service(self.trust_service.for_new_window());
        window.sync_workspace_trust();
        window.sync_extension_trust_state(&self.runtime_loop.ext_loader().read());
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
        let _ = self.create_window_for_request_with_trust(event_loop, req, false);
    }

    fn create_window_for_request_with_trust(
        &mut self,
        event_loop: &ActiveEventLoop,
        req: Option<&OpenRequest>,
        force_restricted_empty_window: bool,
    ) -> Option<WindowId> {
        let mut wb_win = self.new_secondary_window();
        if force_restricted_empty_window {
            wb_win.set_force_restricted_empty_window(true);
            wb_win.sync_extension_trust_state(&self.runtime_loop.ext_loader().read());
        }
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
        match self.spawn_os_window(event_loop, wb_win) {
            Ok(id) => Some(id),
            Err(err) => {
                eprintln!("Failed spawning secondary window: {err}");
                None
            }
        }
    }

    /// File > Duplicate Workspace and File > New Window with Profile: a new window on the
    /// request's folders or workspace file, with its profile active.
    fn create_window_for_new_window_request(
        &mut self,
        event_loop: &ActiveEventLoop,
        req: &rustcode_workbench::window::NewWindowRequest,
    ) {
        let open = (!req.paths.is_empty()).then(|| OpenRequest {
            paths: req.paths.clone(),
            goto: Vec::new(),
            new_window: true,
            reuse_window: false,
        });
        let Some(id) = self.create_window_for_request_with_trust(event_loop, open.as_ref(), false)
        else {
            return;
        };
        let (Some(profile), Some(win)) = (&req.profile, self.windows.get_mut(&id)) else {
            return;
        };
        if win.window.profile_manager.active_profile_id() != profile.as_str() {
            if let Err(err) = win.window.switch_profile_by_id(profile) {
                eprintln!("Failed to open the new window with profile '{profile}': {err}");
            }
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
            Some(folder) => {
                window.open_workspace(folder);
                // Saved tabs come back too, not only the unsaved ones.
                let _ = restore_workbench_state(window, Some(folder.as_path()));
            }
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
                let _ = restore_workbench_state(&mut window, Some(folder.as_path()));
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

    fn close_auxiliary_windows_for_owner(&mut self, owner_id: WindowId) {
        let aux_winit_ids: Vec<(AuxiliaryWindowId, WindowId)> = self
            .aux_id_to_winit
            .iter()
            .filter_map(|(&(owner, aux_id), &winit_id)| {
                (owner == owner_id).then_some((aux_id, winit_id))
            })
            .collect();
        for (aux_id, winit_id) in aux_winit_ids {
            self.aux_id_to_winit.remove(&(owner_id, aux_id));
            self.auxiliary_windows.remove(&winit_id);
        }
    }

    fn finish_and_exit(&mut self, event_loop: &ActiveEventLoop) {
        self.perform_global_shutdown();
        self.auxiliary_windows.clear();
        self.aux_id_to_winit.clear();
        self.windows.clear();
        self.logical_to_winit.clear();
        // On Windows winit 0.30, `wait_for_messages` runs `wait_for_messages_impl` immediately
        // after `about_to_wait` returns without re-checking `exit_code()`. Setting
        // `ControlFlow::Poll` guarantees zero-timeout wakeup so `event_loop.exit()` returns
        // immediately instead of hanging in `MsgWaitForMultipleObjectsEx(INFINITE)`.
        event_loop.set_control_flow(ControlFlow::Poll);
        event_loop.exit();
    }

    fn close_window(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId) {
        self.close_auxiliary_windows_for_owner(window_id);
        let will_exit = self.windows.len() <= 1;
        if let Some(mut win) = self.windows.remove(&window_id) {
            if !win.shutdown_done {
                win.shutdown_done = true;
                let _ = self.runtime_loop.flush_pending_settings_writes(&mut win.window);
                let _ = win.window.save_terminal_sessions_for_exit();
                let _ = win.window.save_webview_states();
                save_native_window_state(&win);
                finalize_window_hot_exit(&mut win.window, will_exit);
                let _ = save_workbench_state(&win.window);
            }
            crate::crash_recovery::unregister_crash_backup_service(&win.window.backup_service);
            self.runtime_loop.cleanup_window(&win.window);
            self.logical_to_winit.remove(&win.logical_id);
            self.window_manager.unregister_window(win.logical_id);
        }
        if let Some(active_logical) = self.window_manager.active_window_id() {
            if let Some(winit_id) = self.logical_to_winit.get(&active_logical) {
                if let Some(active_win) = self.windows.get(winit_id) {
                    self.context.set_active_window(&active_win.window);
                    self.runtime_loop.set_active_window(&active_win.window);
                }
            }
        }
        if self.windows.is_empty() {
            self.finish_and_exit(event_loop);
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
                    let _ = self.runtime_loop.flush_pending_settings_writes(&mut w.window);
                    let _ = w.window.save_terminal_sessions_for_exit();
                    let _ = w.window.save_webview_states();
                    save_native_window_state(w);
                    finalize_window_hot_exit(&mut w.window, true);
                    let _ = save_workbench_state(&w.window);
                }
                crate::crash_recovery::unregister_crash_backup_service(&w.window.backup_service);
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
        self.finish_and_exit(event_loop);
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
                            self.context.set_active_window(&win.window);
                            self.runtime_loop.set_active_window(&win.window);
                            win.os_window.focus_window();
                            sync_native_window_state(win);
                            sync_accessibility_tree(win);
                            win.damage.mark_damaged();
                            self.schedule_dirty = true;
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
        let mut restricted_opens: Vec<PathBuf> = Vec::new();
        let mut new_window_requests = Vec::new();
        for (&wid, win) in &mut self.windows {
            if !win.window.pending_restricted_file_opens.is_empty() {
                restricted_opens.append(&mut win.window.pending_restricted_file_opens);
            }
            if win.window.pending_quit_request {
                win.window.pending_quit_request = false;
                quit = true;
            }
            if win.window.pending_new_window_request {
                win.window.pending_new_window_request = false;
                spawn_count += 1;
            }
            new_window_requests.append(&mut win.window.pending_new_window_requests);
            if win.window.pending_window_close_request {
                win.window.pending_window_close_request = false;
                to_close.push(wid);
            }
        }
        for _ in 0..spawn_count {
            self.create_window_for_request(event_loop, None);
        }
        for req in new_window_requests {
            self.create_window_for_new_window_request(event_loop, &req);
        }
        for path in restricted_opens {
            let req = OpenRequest {
                paths: vec![path],
                goto: Vec::new(),
                new_window: true,
                reuse_window: false,
            };
            self.create_window_for_request_with_trust(event_loop, Some(&req), true);
        }
        for wid in to_close {
            self.request_close_window(event_loop, wid);
        }
        if quit {
            self.request_quit(event_loop);
        }
        self.open_requested_folders();
        self.drain_auxiliary_windows(event_loop);
    }

    fn open_entry_in_auxiliary_host(
        host: &mut WorkbenchWindow,
        entry: &rustcode_workbench::layout::auxiliary::AuxiliaryEditorEntry,
    ) {
        if rustcode_platform::is_file_uri(&entry.uri) {
            let path = rustcode_platform::file_uri_to_path(&entry.uri);
            if path.is_file() {
                host.open_path(&path, false);
            } else {
                host.open_file(&entry.uri, &entry.title, "", false);
            }
        } else {
            host.open_file(&entry.uri, &entry.title, "", false);
        }
        if let Some(ed) = host.view.editor_area.active_editor_mut() {
            let line_count = ed.buffer.read().line_count().max(1);
            let line = entry.cursor_line.min(line_count - 1);
            ed.set_primary_position(rustcode_editor::Position::new(line, entry.cursor_column));
        }
    }

    fn spawn_auxiliary_os_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        owner_id: WindowId,
        aux_id: AuxiliaryWindowId,
        bounds: AuxiliaryWindowBounds,
        initial_uri: &str,
    ) {
        if let Some(&existing_winit) = self.aux_id_to_winit.get(&(owner_id, aux_id)) {
            if let Some(aux_win) = self.auxiliary_windows.get(&existing_winit) {
                aux_win.os_window.focus_window();
            }
            return;
        }
        let wake_cb = self.make_wake_callback();
        let Some(owner) = self.windows.get_mut(&owner_id) else {
            return;
        };
        let spec = owner.window.auxiliary_windows().window(aux_id).cloned();
        let title = spec
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "RustCode".to_string());

        let mut host = WorkbenchWindow::new(
            owner.window.theme.clone(),
            owner.window.keybindings.clone(),
            owner.window.commands.clone(),
            owner.window.context_keys.clone(),
        )
        .with_config(owner.window.config.clone())
        .with_file_system(Arc::clone(&owner.window.file_system))
        .with_storage_backend(Arc::clone(&self.storage_backend))
        .with_clipboard_backend(Arc::clone(&self.clipboard_backend))
        .with_file_dialog_backend(Arc::clone(&self.file_dialog_backend));
        host.set_text_measurer(rustcode_platform::render::desktop_text_measurer());
        host.set_wake_callback(wake_cb);
        host.view.layout.mutate(|l| {
            l.sidebar_visible = false;
            l.secondary_sidebar_visible = false;
            l.panel_visible = false;
            l.title_bar_visible = false;
            l.status_bar_visible = false;
            l.activity_bar_location = ActivityBarLocation::Hidden;
        });

        if let Some(ref s) = spec {
            for entry in &s.editors {
                Self::open_entry_in_auxiliary_host(&mut host, entry);
                if let Some((text, pos, is_dirty)) =
                    resolve_owner_editor_snapshot(owner, &entry.uri)
                {
                    apply_snapshot_to_editor_area(
                        &mut host.view.editor_area,
                        &entry.uri,
                        &text,
                        pos,
                        is_dirty,
                    );
                }
            }
        } else {
            if rustcode_platform::is_file_uri(initial_uri) {
                let p = rustcode_platform::file_uri_to_path(initial_uri);
                if p.is_file() {
                    host.open_path(&p, false);
                } else {
                    host.open_file(initial_uri, initial_uri, "", false);
                }
            } else {
                host.open_file(initial_uri, initial_uri, "", false);
            }
            if let Some((text, pos, is_dirty)) = resolve_owner_editor_snapshot(owner, initial_uri) {
                apply_snapshot_to_editor_area(
                    &mut host.view.editor_area,
                    initial_uri,
                    &text,
                    pos,
                    is_dirty,
                );
            }
        }

        let width = f64::from(bounds.width.max(320.0));
        let height = f64::from(bounds.height.max(240.0));
        let attrs = WindowAttributes::default()
            .with_title(title.clone())
            .with_inner_size(LogicalSize::new(width, height))
            .with_position(LogicalPosition::new(
                f64::from(bounds.x),
                f64::from(bounds.y),
            ))
            .with_decorations(true);

        let Ok(created) = event_loop.create_window(attrs).map(Arc::new) else {
            return;
        };
        let scale = sanitize_scale_factor(created.scale_factor() as f32);
        let phys = created.inner_size();
        let logical_bounds = safe_logical_bounds(phys.width, phys.height, scale);
        let surface = match WgpuRenderSurface::new_for_window(
            Arc::clone(&created),
            phys.width,
            phys.height,
            scale,
        ) {
            Ok(s) => Some(s),
            Err(_) => WgpuRenderSurface::new_for_window_software(
                Arc::clone(&created),
                phys.width,
                phys.height,
                scale,
            )
            .ok(),
        };

        let winit_id = created.id();
        let mut damage = DamageTracker::new();
        damage.mark_damaged();
        let focused = created.has_focus();
        self.aux_id_to_winit.insert((owner_id, aux_id), winit_id);
        self.auxiliary_windows.insert(
            winit_id,
            ManagedAuxiliaryWindow {
                owner_window_id: owner_id,
                aux_id,
                os_window: created,
                surface,
                host_window: host,
                scale_factor: scale,
                bounds: logical_bounds,
                modifiers: Modifiers::none(),
                cursor_pos: Point::zero(),
                click_tracker: ClickTracker::default(),
                start_instant: Instant::now(),
                occluded: false,
                minimized: phys.width == 0 || phys.height == 0,
                focused,
                last_cursor: CursorIcon::Default,
                last_os_title: title,
                damage,
                coalescer: InputCoalescer::default(),
            },
        );
    }

    fn process_auxiliary_window_events(
        &mut self,
        event_loop: &ActiveEventLoop,
        owner_id: WindowId,
        events: Vec<AuxiliaryWindowEvent>,
    ) {
        for ev in events {
            match ev {
                AuxiliaryWindowEvent::Created {
                    id,
                    bounds,
                    initial_uri,
                } => {
                    self.spawn_auxiliary_os_window(event_loop, owner_id, id, bounds, &initial_uri);
                }
                AuxiliaryWindowEvent::EditorMovedIn { id, uri } => {
                    let (spec, snapshot) = if let Some(owner) = self.windows.get_mut(&owner_id) {
                        (
                            owner.window.auxiliary_windows().window(id).cloned(),
                            resolve_owner_editor_snapshot(owner, &uri),
                        )
                    } else {
                        (None, None)
                    };
                    if let Some(&winit_id) = self.aux_id_to_winit.get(&(owner_id, id)) {
                        if let Some(aux_win) = self.auxiliary_windows.get_mut(&winit_id) {
                            if let Some(entry) = spec
                                .as_ref()
                                .and_then(|s| s.editors.iter().find(|e| e.uri == uri))
                            {
                                Self::open_entry_in_auxiliary_host(
                                    &mut aux_win.host_window,
                                    entry,
                                );
                            }
                            if let Some((text, pos, is_dirty)) = snapshot {
                                apply_snapshot_to_editor_area(
                                    &mut aux_win.host_window.view.editor_area,
                                    &uri,
                                    &text,
                                    pos,
                                    is_dirty,
                                );
                            }
                            if let Some(ref s) = spec {
                                if s.title != aux_win.last_os_title {
                                    aux_win.os_window.set_title(&s.title);
                                    aux_win.last_os_title = s.title.clone();
                                }
                            }
                            aux_win.os_window.focus_window();
                            aux_win.damage.mark_damaged();
                        }
                    } else if let Some(s) = spec {
                        if let Some((text, pos, is_dirty)) = snapshot {
                            if let Some(owner) = self.windows.get_mut(&owner_id) {
                                owner.editor_detach_snapshots.insert(
                                    uri.clone(),
                                    EditorDetachSnapshot {
                                        text,
                                        position: pos,
                                        is_dirty,
                                        buf_revision: u64::MAX,
                                    },
                                );
                            }
                        }
                        self.spawn_auxiliary_os_window(event_loop, owner_id, id, s.bounds, &uri);
                    }
                }
                AuxiliaryWindowEvent::EditorReattached { from_window, entry } => {
                    if let Some(&winit_id) = self.aux_id_to_winit.get(&(owner_id, from_window)) {
                        let snapshot_override =
                            self.auxiliary_windows
                                .get_mut(&winit_id)
                                .and_then(|aux_win| {
                                    let is_file = rustcode_platform::is_file_uri(&entry.uri);
                                    let snap = aux_win
                                        .host_window
                                        .view
                                        .editor_area
                                        .any_editor_for_uri(&entry.uri)
                                        .filter(|ed| {
                                            !ed.is_large_file()
                                                && (ed.is_dirty()
                                                    || (!is_file
                                                        && !ed.buffer.read().is_empty()))
                                        })
                                        .map(|ed| {
                                            (ed.text(), ed.primary_position(), ed.is_dirty())
                                        });
                                    let gid = aux_win
                                        .host_window
                                        .view
                                        .editor_area
                                        .model
                                        .active_group_id();
                                    if let Some(tab_idx) = aux_win
                                        .host_window
                                        .view
                                        .editor_area
                                        .model
                                        .current_group_ref()
                                        .tabs
                                        .iter()
                                        .position(|t| t.uri == entry.uri)
                                    {
                                        aux_win
                                            .host_window
                                            .view
                                            .editor_area
                                            .close_tab_in_group(gid, tab_idx);
                                    }
                                    aux_win.damage.mark_damaged();
                                    snap
                                });
                        if let Some((text, pos, is_dirty)) = snapshot_override {
                            if let Some(owner) = self.windows.get_mut(&owner_id) {
                                apply_snapshot_to_editor_area(
                                    &mut owner.window.view.editor_area,
                                    &entry.uri,
                                    &text,
                                    pos,
                                    is_dirty,
                                );
                                owner.damage.mark_damaged();
                            }
                        }
                    }
                }
                AuxiliaryWindowEvent::Closed { id, .. } => {
                    if let Some(winit_id) = self.aux_id_to_winit.remove(&(owner_id, id)) {
                        self.auxiliary_windows.remove(&winit_id);
                    }
                }
            }
        }
    }

    fn drain_auxiliary_windows(&mut self, event_loop: &ActiveEventLoop) {
        let events_by_owner: Vec<(WindowId, Vec<AuxiliaryWindowEvent>)> = self
            .windows
            .iter_mut()
            .filter_map(|(&wid, win)| {
                let evs = win.window.drain_auxiliary_window_events();
                (!evs.is_empty()).then_some((wid, evs))
            })
            .collect();

        for (owner_id, events) in events_by_owner {
            self.process_auxiliary_window_events(event_loop, owner_id, events);
        }
    }

    fn handle_auxiliary_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            let Some(aux_win) = self.auxiliary_windows.remove(&window_id) else {
                return;
            };
            self.aux_id_to_winit
                .remove(&(aux_win.owner_window_id, aux_win.aux_id));

            // Capture unsaved and non-empty untitled edits across both primary and split editors
            // inside the auxiliary OS window so reattach preserves them cleanly in the main window.
            let snapshots = collect_editor_area_snapshots(&aux_win.host_window.view.editor_area);

            let mut sibling_events = Vec::new();
            if let Some(owner) = self.windows.get_mut(&aux_win.owner_window_id) {
                owner.window.on_auxiliary_window_closed(aux_win.aux_id, true);
                sibling_events = owner
                    .window
                    .drain_auxiliary_window_events()
                    .into_iter()
                    .filter(|ev| match ev {
                        AuxiliaryWindowEvent::Closed { id, .. } => *id != aux_win.aux_id,
                        AuxiliaryWindowEvent::EditorReattached { from_window, .. } => {
                            *from_window != aux_win.aux_id
                        }
                        _ => true,
                    })
                    .collect();
                for (uri, text, pos, is_dirty) in snapshots {
                    apply_snapshot_to_editor_area(
                        &mut owner.window.view.editor_area,
                        &uri,
                        &text,
                        pos,
                        is_dirty,
                    );
                }
                owner.window.view.editor_area.sync_dirty_states();
                after_user_action(owner);
                self.schedule_dirty = true;
            }
            if !sibling_events.is_empty() {
                self.process_auxiliary_window_events(
                    event_loop,
                    aux_win.owner_window_id,
                    sibling_events,
                );
            }
            return;
        }

        let Some(aux_win) = self.auxiliary_windows.get_mut(&window_id) else {
            return;
        };
        let owner_id = aux_win.owner_window_id;
        let aux_id = aux_win.aux_id;
        let mut updated_bounds: Option<AuxiliaryWindowBounds> = None;
        let mut focused_changed: Option<bool> = None;

        match event {
            WindowEvent::Resized(new_size) => {
                aux_win.minimized = new_size.width == 0 || new_size.height == 0;
                aux_win.bounds =
                    safe_logical_bounds(new_size.width, new_size.height, aux_win.scale_factor);
                if let Some(surface) = &mut aux_win.surface {
                    surface.resize(new_size.width, new_size.height, aux_win.scale_factor);
                }
                if !aux_win.minimized {
                    aux_win.damage.mark_damaged();
                    let pos = aux_win
                        .os_window
                        .outer_position()
                        .ok()
                        .map(|p| p.to_logical::<f32>(f64::from(aux_win.scale_factor)))
                        .unwrap_or_else(|| LogicalPosition::new(0.0, 0.0));
                    updated_bounds = Some(AuxiliaryWindowBounds {
                        x: pos.x,
                        y: pos.y,
                        width: aux_win.bounds.width(),
                        height: aux_win.bounds.height(),
                    });
                } else {
                    aux_win.damage.reset_redraw_pending();
                }
            }
            WindowEvent::Moved(phys_pos) => {
                if !aux_win.minimized && aux_win.bounds.is_finite_positive() {
                    let logical = phys_pos.to_logical::<f32>(f64::from(aux_win.scale_factor));
                    updated_bounds = Some(AuxiliaryWindowBounds {
                        x: logical.x,
                        y: logical.y,
                        width: aux_win.bounds.width(),
                        height: aux_win.bounds.height(),
                    });
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                aux_win.scale_factor = zoomed_scale(scale_factor, &aux_win.host_window);
                let phys = aux_win.os_window.inner_size();
                aux_win.minimized = phys.width == 0 || phys.height == 0;
                aux_win.bounds = safe_logical_bounds(phys.width, phys.height, aux_win.scale_factor);
                if let Some(surface) = &mut aux_win.surface {
                    surface.resize(phys.width, phys.height, aux_win.scale_factor);
                }
                aux_win.damage.mark_damaged();
            }
            WindowEvent::Occluded(occluded) => {
                aux_win.occluded = occluded;
                if occluded {
                    aux_win.damage.reset_redraw_pending();
                } else {
                    aux_win.damage.mark_damaged();
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                if aux_win
                    .host_window
                    .apply_os_theme_changed(matches!(theme, Theme::Dark))
                {
                    aux_win.damage.mark_damaged();
                }
            }
            WindowEvent::Focused(focused) => {
                aux_win.focused = focused;
                focused_changed = Some(focused);
                if !focused {
                    let _ = aux_win.host_window.on_window_blur_auto_save();
                }
                aux_win.damage.mark_damaged();
            }
            WindowEvent::ModifiersChanged(mods) => {
                let prev = aux_win.modifiers;
                aux_win.modifiers = translate_winit_modifiers(mods.state());
                if prev != aux_win.modifiers
                    && aux_win.host_window.on_modifiers_changed(aux_win.modifiers)
                {
                    aux_win.damage.mark_damaged();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let scan_code = winit_physical_key_to_scan_code(event.physical_key);
                if let Some(input_ev) = translate_winit_key_event(
                    &event.logical_key,
                    Some(event.physical_key),
                    event.text.as_deref(),
                    event.state,
                    aux_win.modifiers,
                ) {
                    aux_win.host_window.dispatch_event_with_scan_code(
                        &input_ev,
                        scan_code,
                        aux_win.bounds,
                    );
                    aux_win.damage.mark_damaged();
                }
            }
            WindowEvent::Ime(ime) => {
                if let Some(input_ev) = translate_winit_ime(&ime) {
                    aux_win.host_window.dispatch_event(&input_ev, aux_win.bounds);
                    aux_win.damage.mark_damaged();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = aux_win.scale_factor as f64;
                let logical = Point::new(
                    (position.x / scale) as f32,
                    (position.y / scale) as f32,
                );
                aux_win.cursor_pos = logical;
                aux_win.coalescer.push_cursor_move(logical);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(btn) = translate_winit_mouse_button(button) {
                    let input_ev = match state {
                        ElementState::Pressed => {
                            let ts_ms = aux_win.start_instant.elapsed().as_millis() as u64;
                            let count = aux_win
                                .click_tracker
                                .register_click(btn, aux_win.cursor_pos, ts_ms);
                            InputEvent::MouseDown(
                                MouseEvent::new(aux_win.cursor_pos, btn)
                                    .with_click_count(count)
                                    .with_modifiers(aux_win.modifiers),
                            )
                        }
                        ElementState::Released => InputEvent::MouseUp(
                            MouseEvent::new(aux_win.cursor_pos, btn)
                                .with_modifiers(aux_win.modifiers),
                        ),
                    };
                    aux_win.host_window.dispatch_event(&input_ev, aux_win.bounds);
                    aux_win.damage.mark_damaged();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let line_h = aux_win.host_window.font_metrics.line_height;
                let scroll_ev = translate_winit_mouse_wheel(
                    delta,
                    aux_win.cursor_pos,
                    aux_win.modifiers,
                    line_h,
                    aux_win.scale_factor,
                );
                aux_win.host_window.dispatch_event(&scroll_ev, aux_win.bounds);
                aux_win.damage.mark_damaged();
            }
            WindowEvent::RedrawRequested => {
                let scale =
                    zoomed_scale(aux_win.os_window.scale_factor(), &aux_win.host_window);
                if (scale - aux_win.scale_factor).abs() >= 1e-4 {
                    aux_win.scale_factor = scale;
                    let phys = aux_win.os_window.inner_size();
                    aux_win.bounds = safe_logical_bounds(phys.width, phys.height, scale);
                    if let Some(surface) = &mut aux_win.surface {
                        surface.resize(phys.width, phys.height, scale);
                    }
                }
                aux_win.damage.begin_paint();
                if let Some(pos) = aux_win.coalescer.take_cursor_move() {
                    let mv = InputEvent::MouseMove(MouseMoveEvent { position: pos });
                    aux_win.host_window.dispatch_event(&mv, aux_win.bounds);
                    let icon = cursor_shape_to_winit(
                        aux_win
                            .host_window
                            .view
                            .cursor_shape_at(aux_win.cursor_pos, aux_win.bounds),
                    );
                    if icon != aux_win.last_cursor {
                        aux_win.last_cursor = icon;
                        aux_win.os_window.set_cursor(icon);
                    }
                }
                if !aux_win.occluded
                    && !aux_win.minimized
                    && aux_win.bounds.is_finite_positive()
                {
                    if let Some(surface) = &mut aux_win.surface {
                        let sz = surface.size();
                        if sz.width > 0.0 && sz.height > 0.0 {
                            let scene = aux_win.host_window.build_scene(sz);
                            surface.render_scene(&scene);
                        }
                    }
                }
            }
            _ => {}
        }

        if let Some(bounds) = updated_bounds {
            if let Some(owner) = self.windows.get_mut(&owner_id) {
                let _ = owner.window.update_auxiliary_window_bounds(aux_id, bounds);
            }
        }
        if focused_changed == Some(true) {
            if let Some(owner) = self.windows.get_mut(&owner_id) {
                let _ = owner.window.auxiliary_windows_mut().focus_window(aux_id);
            }
        }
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
                    && (if is_code_workspace_file(&path) {
                        win.window
                            .view
                            .workspace
                            .workspace_file()
                            .is_some_and(|f| rustcode_platform::paths_equivalent(f, &path))
                    } else {
                        win.window
                            .view
                            .workspace
                            .folders()
                            .iter()
                            .any(|f| rustcode_platform::paths_equivalent(&f.path, &path))
                    })
            });
            if let Some((_, win)) = owner {
                win.os_window.set_minimized(false);
                win.os_window.focus_window();
                continue;
            }
            let Some(win) = self.windows.get_mut(&id) else {
                continue;
            };
            if is_code_workspace_file(&path) {
                if let Err(err) = win.window.open_workspace_file(&path) {
                    win.window.view.notifications.push_builtin_info(
                        "builtin:openWorkspace",
                        &format!("Failed to open workspace '{}': {err}", path.display()),
                        &[],
                    );
                }
            } else {
                win.window.open_workspace(&path);
            }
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
            self.schedule_dirty = true;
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
        self.finish_and_exit(event_loop);
    }

    fn has_immediate_runtime_request(&self) -> bool {
        self.windows.values().any(|win| {
            win.window.pending_debug_start
                || win.window.pending_ext_host_restart_request
                || win.window.has_pending_ext_lifecycle_work()
                || !win.window.pending_update_requests.is_empty()
                || !win.window.pending_migration_requests.is_empty()
                || !win.window.command_sink.pending_commands.lock().is_empty()
                || win.window.dap_client.is_some()
                || win.window.has_active_background_work()
        })
    }

    /// Execute one runtime tick across all windows, syncing native/IME/webview state and marking
    /// damage ONLY when runtime state actually changed (or during smoke runs), then recompute the
    /// next wake deadline (`None` when completely idle -> `ControlFlow::Wait`).
    fn run_runtime_tick(&mut self, event_loop: &ActiveEventLoop) {
        let tick_started = Instant::now();
        self.runtime_tick_requested = false;
        RUNTIME_WAKE_PENDING.store(false, Ordering::Release);

        let is_smoke = self.smoke.is_some();
        for win in self.windows.values_mut() {
            if !win.window.command_sink.pending_commands.lock().is_empty() {
                capture_active_editor_detach_snapshot(win);
            }
            let changed = self.runtime_loop.tick_reporting_change(&mut win.window);
            if is_smoke {
                SMOKE_TICKS.fetch_add(1, Ordering::Relaxed);
                win.damage.mark_damaged();
            }
            if changed || is_smoke {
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
                sync_accessibility_tree(win);
                win.damage.mark_damaged();
            }
        }
        self.process_ipc_requests(event_loop);
        self.drain_window_spawn_or_close(event_loop);
        self.drive_test(event_loop);
        if event_loop.exiting() {
            return;
        }
        #[cfg(target_os = "macos")]
        self.sync_native_menu();

        let now = Instant::now();
        let mut next_tick: Option<Instant> = None;
        if self.smoke.is_some()
            || self.driver.as_ref().is_some_and(|d| d.idle.is_none())
        {
            next_tick = Some(now + RUNTIME_COALESCE_DELAY);
        }
        let min_wake = now + Duration::from_millis(16);
        for win in self.windows.values() {
            if let Some(due) = self.runtime_loop.next_wake_deadline(&win.window, now) {
                let safe_due = due.max(min_wake);
                next_tick = Some(match next_tick {
                    Some(cur) => cur.min(safe_due),
                    None => safe_due,
                });
            }
        }
        self.next_runtime_tick = next_tick;

        if self.smoke.is_some() {
            let ms = u32::try_from(tick_started.elapsed().as_millis()).unwrap_or(u32::MAX);
            SMOKE_SLOWEST_TICK_MS.fetch_max(ms, Ordering::Relaxed);
        }
    }
}

impl ApplicationHandler<DesktopWakeEvent> for DesktopApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.wake_installed {
            self.wake_installed = true;
            self.runtime_loop.set_wake_callback(self.make_wake_callback());
        }

        if let Some(mut initial) = self.initial_window.take() {
            startup_trace::mark("event loop resumed");
            // Automated runs open exactly what they asked for.
            if self.smoke.is_none() && self.driver.is_none() {
                self.restore_into_blank_window(&mut initial);
            }
            initial.show_startup_editor();
            let restored = initial.backup_service.workspace_dir();
            if let Err(err) = self.spawn_os_window(event_loop, initial) {
                eprintln!("{err}");
                self.finish_and_exit(event_loop);
                return;
            }
            startup_trace::mark("first window set up");
            if self.smoke.is_some() {
                smoke_trace("window created");
            }
            // Automated runs open exactly the window they asked for.
            if self.smoke.is_none() && self.driver.is_none() {
                self.reopen_backed_up_windows(event_loop, restored);
            }
            self.runtime_tick_requested = true;
        }

        #[cfg(target_os = "macos")]
        self.sync_native_menu();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: DesktopWakeEvent) {
        match event {
            DesktopWakeEvent::RuntimeWake => {
                self.runtime_tick_requested = true;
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
                    let _ = flush_coalesced_input(win);
                    capture_active_editor_detach_snapshot(win);
                    win.window.run_menu_command(&command);
                    after_user_action(win);
                    self.schedule_dirty = true;
                }
                self.drain_window_spawn_or_close(event_loop);
                #[cfg(target_os = "macos")]
                self.sync_native_menu();
            }
            DesktopWakeEvent::OpenUrl(raw_url) => {
                let target = self
                    .windows
                    .iter()
                    .find(|(_, win)| win.os_window.has_focus())
                    .or_else(|| self.windows.iter().next())
                    .map(|(id, _)| *id);
                if let Some(win) = target.and_then(|id| self.windows.get_mut(&id)) {
                    let _ = crate::runtime::dispatch_rustcode_uri_to_window(&mut win.window, &raw_url);
                    after_user_action(win);
                    self.schedule_dirty = true;
                }
                self.drain_window_spawn_or_close(event_loop);
            }
            DesktopWakeEvent::IpcOpenRequest => {
                self.process_ipc_requests(event_loop);
                self.drain_window_spawn_or_close(event_loop);
                self.schedule_dirty = true;
            }
            DesktopWakeEvent::AccessKit(ak_event) => {
                let mut acted = false;
                if let Some(win) = self.windows.get_mut(&ak_event.window_id) {
                    match ak_event.window_event {
                        accesskit_winit::WindowEvent::InitialTreeRequested => {
                            win.accesskit_active = true;
                            win.window.set_accesskit_active(true);
                            win.accesskit_bridge.set_scale_factor(win.scale_factor);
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
                            if let Some(action) =
                                win.accesskit_bridge.map_extended_action_request(&req)
                            {
                                capture_active_editor_detach_snapshot(win);
                                if win.window.dispatch_extended_accessibility_action(action) {
                                    sync_ime_state(win);
                                    sync_native_window_state(win);
                                    sync_accessibility_tree(win);
                                    win.damage.mark_damaged();
                                    self.schedule_dirty = true;
                                    acted = true;
                                }
                            }
                        }
                        accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                            win.accesskit_active = false;
                            win.window.set_accesskit_active(false);
                            win.accesskit_bridge.reset_diff_state();
                        }
                    }
                }
                if acted {
                    self.drain_window_spawn_or_close(event_loop);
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
        if self.auxiliary_windows.contains_key(&window_id) {
            self.handle_auxiliary_window_event(event_loop, window_id, event);
            return;
        }

        if let Some(win) = self.windows.get_mut(&window_id) {
            win.accesskit_adapter.process_event(&win.os_window, &event);
        }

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
        let mut mark_schedule_dirty = false;

        match event {
            WindowEvent::Resized(new_size) => {
                win.minimized = new_size.width == 0 || new_size.height == 0;
                win.bounds =
                    safe_logical_bounds(new_size.width, new_size.height, win.scale_factor);
                win.coalescer.push_resize(new_size.width, new_size.height);
                if win.minimized {
                    win.damage.reset_redraw_pending();
                    win.window
                        .sync_webview_presentation(win.bounds, false, false);
                } else {
                    win.damage.mark_damaged();
                }
            }
            WindowEvent::Moved(_) => {
                update_normal_window_bounds(win);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                win.scale_factor = zoomed_scale(scale_factor, &win.window);
                win.accesskit_bridge.set_scale_factor(win.scale_factor);
                let _ = win.coalescer.take_resize();
                let phys = win.os_window.inner_size();
                win.minimized = phys.width == 0 || phys.height == 0;
                if let Some(surface) = &mut win.surface {
                    surface.resize(phys.width, phys.height, win.scale_factor);
                }
                win.bounds = safe_logical_bounds(phys.width, phys.height, win.scale_factor);
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), true);
                sync_native_window_state(win);
                sync_ime_state(win);
                sync_accessibility_tree(win);
                update_normal_window_bounds(win);
                if can_present_window(win) {
                    win.damage.mark_damaged();
                } else {
                    win.damage.reset_redraw_pending();
                }
            }
            WindowEvent::Occluded(occluded) => {
                win.occluded = occluded;
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);
                if occluded {
                    win.damage.reset_redraw_pending();
                } else {
                    win.damage.mark_damaged();
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                let is_dark = matches!(theme, Theme::Dark);
                if win.window.apply_os_theme_changed(is_dark) {
                    win.damage.mark_damaged();
                }
            }
            WindowEvent::HoveredFile(path) => {
                if !win.hovered_drop_files.contains(&path) {
                    win.hovered_drop_files.push(path);
                }
                win.window.view.os_drop_overlay = Some(win.hovered_drop_files.len());
                win.damage.mark_damaged();
            }
            WindowEvent::HoveredFileCancelled => {
                win.hovered_drop_files.clear();
                win.window.view.os_drop_overlay = None;
                win.damage.mark_damaged();
            }
            WindowEvent::DroppedFile(path) => {
                let _ = flush_coalesced_input(win);
                win.hovered_drop_files.clear();
                win.window.view.os_drop_overlay = None;
                workspace_roots_changed = apply_dropped_path(win, &path);
                mark_schedule_dirty = true;
            }
            WindowEvent::ModifiersChanged(mods) => {
                let prev = win.modifiers;
                win.modifiers = translate_winit_modifiers(mods.state());
                if prev != win.modifiers && win.window.on_modifiers_changed(win.modifiers) {
                    after_user_action(win);
                    mark_schedule_dirty = true;
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let _ = flush_coalesced_input(win);
                let scan_code = winit_physical_key_to_scan_code(event.physical_key);
                if event.state == ElementState::Pressed
                    && matches!(event.logical_key, Key::Named(NamedKey::Insert))
                    && win.window.send_terminal_insert_key(win.modifiers)
                {
                    after_user_action(win);
                    mark_schedule_dirty = true;
                } else if let Some(input_ev) = translate_winit_key_event(
                    &event.logical_key,
                    Some(event.physical_key),
                    event.text.as_deref(),
                    event.state,
                    win.modifiers,
                ) {
                    deliver_input_with_scan_code(win, &input_ev, scan_code);
                    mark_schedule_dirty = true;
                }
            }
            WindowEvent::Ime(ime) => {
                let _ = flush_coalesced_input(win);
                if let Some(input_ev) = translate_winit_ime(&ime) {
                    reset_caret_blink(win);
                    win.window.dispatch_event(&input_ev, win.bounds);
                    sync_native_window_state(win);
                    sync_ime_state(win);
                    sync_accessibility_tree(win);
                    win.damage.mark_damaged();
                    mark_schedule_dirty = true;
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = win.scale_factor as f64;
                let logical = Point::new(
                    (position.x / scale) as f32,
                    (position.y / scale) as f32,
                );
                win.cursor_pos = logical;
                win.coalescer.push_cursor_move(logical);
            }
            WindowEvent::CursorLeft { .. } => {
                if flush_coalesced_input(win) {
                    mark_schedule_dirty = true;
                }
                let mut hover_cleared = false;
                if win.window.view.title_bar.hovered_menu_index.take().is_some() {
                    hover_cleared = true;
                }
                if win
                    .window
                    .view
                    .title_bar
                    .hovered_dropdown_index
                    .take()
                    .is_some()
                {
                    hover_cleared = true;
                }
                if win
                    .window
                    .view
                    .title_bar
                    .hovered_submenu_index
                    .take()
                    .is_some()
                {
                    hover_cleared = true;
                }
                if win.window.view.search_view.clear_hover() {
                    hover_cleared = true;
                }
                if win.window.view.clear_pointer_hover() {
                    hover_cleared = true;
                }
                if win.window.view.explorer.tree_hovered {
                    win.window.view.explorer.tree_hovered = false;
                    hover_cleared = true;
                }
                if win.window.view.explorer.hovered_drop_dir.take().is_some() {
                    hover_cleared = true;
                }
                if let Some(menu) = &mut win.window.view.status_bar.context_menu {
                    if menu.hovered_index.take().is_some() {
                        hover_cleared = true;
                    }
                }
                if hover_cleared {
                    win.damage.mark_damaged();
                }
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
                let _ = flush_coalesced_input(win);
                let command = if button == WinitMouseButton::Back {
                    "workbench.action.navigateBack"
                } else {
                    "workbench.action.navigateForward"
                };
                win.window.handle_builtin_command_effects(command);
                sync_native_window_state(win);
                win.damage.mark_damaged();
                mark_schedule_dirty = true;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let _ = flush_coalesced_input(win);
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
                        sync_accessibility_tree(win);
                        update_window_cursor(win);
                        win.damage.mark_damaged();
                        mark_schedule_dirty = true;
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let line_h = win.window.font_metrics.line_height;
                if let InputEvent::ScrollWheel(scroll) = translate_winit_mouse_wheel(
                    delta,
                    win.cursor_pos,
                    win.modifiers,
                    line_h,
                    win.scale_factor,
                ) {
                    if let Some(prev) = win.coalescer.push_scroll(
                        scroll.position,
                        scroll.delta_x,
                        scroll.delta_y,
                        scroll.modifiers,
                    ) {
                        if dispatch_scroll(win, prev) {
                            mark_schedule_dirty = true;
                        }
                    }
                }
            }
            WindowEvent::Focused(true) => {
                let _ = flush_coalesced_input(win);
                win.focused = true;
                focus_gained = true;
                win.window.view.title_bar.inactive = false;
                win.window.notify_window_focus_changed(true);
                reset_caret_blink(win);
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);
                sync_ime_state(win);
                sync_accessibility_tree(win);
                if win.window.view.layout.sidebar_visible
                    && matches!(
                        win.window.view.layout.active_sidebar_view.as_str(),
                        "scm" | "workbench.view.scm"
                    )
                {
                    win.window.request_scm_refresh();
                    mark_schedule_dirty = true;
                }
                win.damage.mark_damaged();
            }
            WindowEvent::Focused(false) => {
                let _ = flush_coalesced_input(win);
                win.focused = false;
                win.window.view.title_bar.inactive = true;
                win.window.notify_window_focus_changed(false);
                if !win.caret_blink_on {
                    win.caret_blink_on = true;
                    win.window.view.set_caret_blink_visible(true);
                }
                self.runtime_loop.on_window_blur(&mut win.window);
                sync_accessibility_tree(win);
                win.damage.mark_damaged();
                mark_schedule_dirty = true;
            }
            WindowEvent::RedrawRequested => {
                apply_zoom(win);
                let frame_start = Instant::now();
                win.damage.begin_paint();
                if flush_coalesced_input(win) {
                    mark_schedule_dirty = true;
                }
                // `flush_coalesced_input` may mark damage for newly flushed resize/scroll/move
                // that we are about to paint in this exact frame; clear it so paint never
                // unconditionally re-dirties itself.
                win.damage.begin_paint();

                attach_webviews_to_window(
                    &mut win.window,
                    &win.os_window,
                    &mut win.attached_webviews,
                );
                win.window
                    .sync_webview_presentation(win.bounds, can_present_window(win), false);

                if can_present_window(win) {
                    // Advance frame-rate-independent animations BEFORE building the scene so
                    // smooth scrolling has zero extra frame lag and cleanly stops when settled.
                    if win.window.has_active_animations() {
                        let now = Instant::now();
                        let dt = win.last_animation_frame.map_or(1.0 / 60.0, |prev| {
                            now.saturating_duration_since(prev).as_secs_f32()
                        });
                        win.last_animation_frame = Some(now);
                        let _ = win.window.advance_animations_dt(dt);
                    } else {
                        win.last_animation_frame = None;
                    }

                    if win.surface.is_none()
                        || win
                            .surface
                            .as_mut()
                            .is_some_and(WgpuRenderSurface::take_needs_recreate)
                    {
                        recreate_window_surface(win);
                    }
                    let capture_scene = self.smoke.is_some() || self.driver.is_some();
                    let mut presented_this_frame = false;
                    if let Some(surface) = &mut win.surface {
                        let sz = surface.size();
                        if sz.width > 0.0 && sz.height > 0.0 {
                            let layout_started = Instant::now();
                            let scene = win.window.build_scene(sz);
                            rustcode_workbench::window::report_slow("layout", layout_started);
                            let draw_started = Instant::now();
                            surface.render_scene(&scene);
                            rustcode_workbench::window::report_slow("drawing", draw_started);
                            if surface.take_needs_recreate() {
                                recreate_window_surface(win);
                                if let Some(recovered) = &mut win.surface {
                                    let r_sz = recovered.size();
                                    if r_sz.width > 0.0 && r_sz.height > 0.0 {
                                        let retry_scene = win.window.build_scene(r_sz);
                                        recovered.render_scene(&retry_scene);
                                        let stats = *recovered.last_frame_stats();
                                        if recovered.is_healthy()
                                            && !recovered.is_minimized()
                                            && stats.draw_calls > 0
                                            && stats.quad_count > 0
                                        {
                                            presented_this_frame = true;
                                            win.presented_swapchain_frames += 1;
                                            win.last_presented_stats = stats;
                                            if capture_scene {
                                                win.last_presented_scene = Some(retry_scene);
                                            }
                                        }
                                    }
                                }
                            } else {
                                let stats = *surface.last_frame_stats();
                                if surface.is_healthy()
                                    && !surface.is_minimized()
                                    && stats.draw_calls > 0
                                    && stats.quad_count > 0
                                {
                                    presented_this_frame = true;
                                    win.presented_swapchain_frames += 1;
                                    if win.presented_swapchain_frames == 1 {
                                        startup_trace::mark("first frame presented");
                                    }
                                    win.last_presented_stats = stats;
                                    if capture_scene {
                                        win.last_presented_scene = Some(scene);
                                    }
                                }
                            }
                        }
                    }

                    sync_accessibility_tree(win);

                    // Request next VSync frame ONLY while an animation is still moving.
                    if can_present_window(win)
                        && win.surface.is_some()
                        && win.window.has_active_animations()
                    {
                        win.damage.mark_damaged();
                    } else {
                        win.last_animation_frame = None;
                    }

                    if let Some(driver) = &mut self.driver {
                        driver.report.redraws += 1;
                        driver.max_frame = driver.max_frame.max(frame_start.elapsed());
                    }
                    if let Some(smoke) = &mut self.smoke {
                        if presented_this_frame {
                            smoke.frames_remaining = smoke.frames_remaining.saturating_sub(1);
                            smoke_trace(&format!(
                                "swapchain frame presented, {} to go (quads={}, glyphs={})",
                                smoke.frames_remaining,
                                win.last_presented_stats.quad_count,
                                win.last_presented_stats.glyph_count
                            ));
                            if smoke.frames_remaining == 0 {
                                let result = capture_smoke_screenshot(win, &smoke.path);
                                smoke_trace(&format!("captured: {result:?}"));
                                self.smoke_result = Some(result);
                                smoke_finished = true;
                            } else {
                                win.damage.mark_damaged();
                            }
                        } else {
                            win.damage.mark_damaged();
                        }
                    }
                } else {
                    win.last_animation_frame = None;
                    if self.smoke.is_some() {
                        win.damage.mark_damaged();
                    }
                }
            }
            _ => {}
        }

        if mark_schedule_dirty {
            self.schedule_dirty = true;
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
            self.finish_and_exit(event_loop);
            smoke_trace("leaving the event loop");
            return;
        }

        if focus_gained {
            self.window_manager.set_focused(logical_id);
            if let Some(win) = self.windows.get(&window_id) {
                self.context.set_active_window(&win.window);
                self.runtime_loop.set_active_window(&win.window);
            }
        }
        self.drain_window_spawn_or_close(event_loop);
        #[cfg(target_os = "macos")]
        if focus_gained || mark_schedule_dirty {
            self.sync_native_menu();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if event_loop.exiting() {
            event_loop.set_control_flow(ControlFlow::Poll);
            return;
        }
        if self.windows.is_empty() {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }

        // 1. Flush high-frequency coalesced input (resize / cursor move / scroll) once per frame.
        for win in self.windows.values_mut() {
            if flush_coalesced_input(win) {
                self.schedule_dirty = true;
            }
        }

        let now = Instant::now();

        // 2. Coalesce user-triggered runtime housekeeping into a single near-term tick (or run
        // immediately for explicit commands like debug start / ext-host restart / updates).
        if self.schedule_dirty {
            self.schedule_dirty = false;
            if self.has_immediate_runtime_request() {
                self.runtime_tick_requested = true;
            } else {
                let due = now + RUNTIME_COALESCE_DELAY;
                self.next_runtime_tick = Some(match self.next_runtime_tick {
                    Some(cur) => cur.min(due),
                    None => due,
                });
            }
        }

        // 3. Run runtime tick ONLY when woken by background work, driver deadline, or a due timer.
        let driver_idle_due = self
            .driver
            .as_ref()
            .and_then(|d| d.idle)
            .is_some_and(|(deadline, _, _)| now >= deadline);
        let timer_due = self.next_runtime_tick.is_some_and(|due| now >= due);
        if self.runtime_tick_requested || timer_due || driver_idle_due {
            self.run_runtime_tick(event_loop);
            if event_loop.exiting() {
                event_loop.set_control_flow(ControlFlow::Poll);
                return;
            }
            if self.windows.is_empty() {
                return;
            }
        }

        // 4. Advance caret blink ONLY for focused, presentable, editable, non-solid windows.
        let now = Instant::now();
        let mut earliest_caret_blink: Option<Instant> = None;
        for win in self.windows.values_mut() {
            let solid_cursor = solid_cursor_for_window(win);
            let can_present = can_present_window(win);
            let has_caret = win.window.view.has_blinking_caret();
            if should_blink_caret(win.focused, can_present, has_caret, solid_cursor) {
                if now.saturating_duration_since(win.last_caret_blink) >= CARET_BLINK_INTERVAL {
                    win.last_caret_blink = now;
                    win.caret_blink_on = !win.caret_blink_on;
                    win.window.view.set_caret_blink_visible(win.caret_blink_on);
                    win.damage.mark_damaged();
                }
                if let Some(due) = next_caret_blink_deadline(
                    win.focused,
                    can_present,
                    has_caret,
                    solid_cursor,
                    win.last_caret_blink,
                ) {
                    earliest_caret_blink = Some(match earliest_caret_blink {
                        Some(cur) => cur.min(due),
                        None => due,
                    });
                }
            } else if !win.caret_blink_on {
                win.caret_blink_on = true;
                win.window.view.set_caret_blink_visible(true);
                if can_present {
                    win.damage.mark_damaged();
                }
            }
        }

        // 4b. Show chrome tooltips whose hover delay has passed, and wake for the next one.
        for win in self.windows.values_mut() {
            if win.window.view.poll_tooltip(now) {
                win.damage.mark_damaged();
            }
            if let Some(due) = win.window.view.tooltip_deadline() {
                earliest_caret_blink = Some(match earliest_caret_blink {
                    Some(cur) => cur.min(due),
                    None => due,
                });
            }
            // Scrollbar sliders fading out: repaint at about 60 fps until they are gone.
            if win.window.view.is_animating(now) {
                win.damage.mark_damaged();
                let due = now + Duration::from_millis(16);
                earliest_caret_blink = Some(match earliest_caret_blink {
                    Some(cur) => cur.min(due),
                    None => due,
                });
            }
        }

        // 5. Issue at most one OS redraw request per damaged, presentable window (main + auxiliary).
        let mut any_redraw_pending = false;
        for win in self.windows.values_mut() {
            let can_present = can_present_window(win);
            if win.damage.take_redraw_request(can_present) {
                win.request_redraw();
            }
            any_redraw_pending |= win.damage.is_redraw_requested();
        }
        for aux_win in self.auxiliary_windows.values_mut() {
            let can_present = !aux_win.occluded
                && !aux_win.minimized
                && !aux_win.os_window.is_minimized().unwrap_or(false)
                && aux_win.bounds.is_finite_positive();
            if aux_win.damage.take_redraw_request(can_present) {
                aux_win.os_window.request_redraw();
            }
            any_redraw_pending |= aux_win.damage.is_redraw_requested();
        }

        // 6. Sleep cleanly until the next genuine event or timer (NEVER ControlFlow::Poll).
        let driver_deadline = self.driver.as_ref().and_then(|d| d.idle).map(|(t, _, _)| t);
        let control_flow = compute_idle_control_flow(
            any_redraw_pending,
            earliest_caret_blink,
            self.next_runtime_tick,
            driver_deadline,
        );
        event_loop.set_control_flow(control_flow);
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
    let resolved = opts
        .resolve_app_paths()
        .map_err(|e| format!("Failed to resolve application paths: {e}"))?;
    let _transient_guard = resolved.transient_guard;
    let app_paths = resolved.paths;
    let mut opts = opts;
    opts.user_data_dir = Some(app_paths.user_data_dir.clone());
    opts.extensions_dir = Some(app_paths.extensions_dir.clone());
    opts.transient = false;
    let request = OpenRequest::from_cli(&opts).with_absolute_paths();
    if startup_trace::enabled() {
        startup_trace::mark("desktop start");
        // Idle memory once the window has settled.
        std::thread::spawn(|| {
            for secs in [3u64, 7, 10, 10] {
                std::thread::sleep(Duration::from_secs(secs));
                startup_trace::mark("idle");
            }
        });
    }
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

    startup_trace::mark("single-instance check done");
    // The system font scan has no inputs, so let it run while the services start.
    rustcode_platform::render::prewarm_system_fonts();
    let bootstrapped = bootstrap_app(&opts, true)?;
    startup_trace::mark("services started");
    if opts.smoke_screenshot.is_some() {
        smoke_trace("services started");
    }
    // Keep the RuntimeLoop Tokio runtime entered on the desktop UI thread for the full
    // lifetime of the winit event loop so every `Handle::try_current()` LSP/DAP/TreeView
    // call site works live on the UI thread.
    let runtime_handle = bootstrapped.runtime_loop.tokio_handle().clone();
    let _rt_guard = runtime_handle.enter();

    let event_loop = build_event_loop()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    *wake_slot.lock() = Some(proxy.clone());
    startup_trace::mark("event loop built");
    let mut app = DesktopApp::new(bootstrapped, proxy, ipc_server);
    app.driver = driver;
    app.smoke = opts.smoke_screenshot.clone().map(|path| SmokeCapture {
        path,
        frames_remaining: opts.smoke_frames.unwrap_or(DEFAULT_SMOKE_FRAMES).max(1),
    });
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Desktop event loop error: {e}"))?;
    drop(_rt_guard);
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
    let runtime_handle = bootstrapped.runtime_loop.tokio_handle().clone();
    let _rt_guard = runtime_handle.enter();
    let event_loop = build_event_loop()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let mut app = DesktopApp::new(bootstrapped, proxy, None);
    let res = event_loop
        .run_app(&mut app)
        .map_err(|e| format!("Desktop event loop error: {e}"));
    drop(_rt_guard);
    res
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

    #[test]
    fn test_idle_control_flow_waits_without_polling() {
        let now = Instant::now();
        // Completely idle -> indefinite Wait (never Poll)
        assert_eq!(
            compute_idle_control_flow(false, None, None, None),
            ControlFlow::Wait
        );
        // Redraw pending with no timer -> Wait (OS paint wakes immediately)
        assert_eq!(
            compute_idle_control_flow(true, None, None, None),
            ControlFlow::Wait
        );

        // Multiple deadlines -> WaitUntil with the earliest deadline
        let t_blink = now + Duration::from_millis(530);
        let t_runtime = now + Duration::from_millis(120);
        let t_driver = now + Duration::from_secs(2);
        assert_eq!(
            compute_idle_control_flow(false, Some(t_blink), Some(t_runtime), Some(t_driver)),
            ControlFlow::WaitUntil(t_runtime)
        );
        assert_eq!(
            compute_idle_control_flow(false, Some(t_blink), None, Some(t_driver)),
            ControlFlow::WaitUntil(t_blink)
        );
        assert_ne!(
            compute_idle_control_flow(true, Some(t_blink), Some(t_runtime), None),
            ControlFlow::Poll
        );
    }

    #[test]
    fn test_damage_tracker_gates_spurious_redraws() {
        let mut tracker = DamageTracker::new();
        // Clean window never requests a redraw
        assert!(!tracker.is_damaged());
        assert!(!tracker.take_redraw_request(true));
        assert!(!tracker.is_redraw_requested());

        // Multiple mark_damaged calls coalesce into at most one redraw request in flight
        tracker.mark_damaged();
        tracker.mark_damaged();
        assert!(tracker.take_redraw_request(true));
        assert!(tracker.is_redraw_requested());
        assert!(!tracker.take_redraw_request(true));

        // begin_paint clears both flags and does NOT unconditionally re-dirty
        tracker.begin_paint();
        assert!(!tracker.is_damaged());
        assert!(!tracker.is_redraw_requested());
        assert!(!tracker.take_redraw_request(true));

        // Minimized/occluded window never requests a redraw, retains damage until visible
        tracker.mark_damaged();
        assert!(!tracker.take_redraw_request(false));
        assert!(tracker.is_damaged());
        assert!(!tracker.is_redraw_requested());
        assert!(tracker.take_redraw_request(true));
    }

    #[test]
    fn test_caret_blink_only_when_focused_presentable_editable() {
        let now = Instant::now();
        // Focused + visible + editable + blinking -> schedules exact 530ms deadline
        assert!(should_blink_caret(true, true, true, false));
        assert_eq!(
            next_caret_blink_deadline(true, true, true, false, now),
            Some(now + CARET_BLINK_INTERVAL)
        );

        // Unfocused window -> zero wakeups
        assert!(!should_blink_caret(false, true, true, false));
        assert_eq!(next_caret_blink_deadline(false, true, true, false, now), None);

        // Minimized or occluded -> zero wakeups
        assert!(!should_blink_caret(true, false, true, false));
        assert_eq!(next_caret_blink_deadline(true, false, true, false, now), None);

        // Non-editable view (Welcome/Explorer/Settings) -> zero wakeups
        assert!(!should_blink_caret(true, true, false, false));
        assert_eq!(next_caret_blink_deadline(true, true, false, false, now), None);

        // Solid cursor setting -> zero wakeups
        assert!(!should_blink_caret(true, true, true, true));
        assert_eq!(next_caret_blink_deadline(true, true, true, true, now), None);
    }

    #[test]
    fn test_text_only_key_events_type_their_text() {
        use winit::keyboard::{NativeKey, NativeKeyCode};
        // Windows `VK_PACKET` (0xE7): no identified key, only the `WM_CHAR` text.
        let packet = Key::Unidentified(NativeKey::Windows(0xE7));
        let no_physical = Some(PhysicalKey::Unidentified(NativeKeyCode::Windows(0)));
        for ch in ["a", "é", "你", ":"] {
            let ev = translate_winit_key_event_for_platform(
                &packet,
                no_physical,
                Some(ch),
                ElementState::Pressed,
                Modifiers::none(),
                false,
            );
            match ev {
                Some(InputEvent::KeyDown(ke)) => {
                    assert_eq!(ke.key, KeyCode::Char(ch.chars().next().unwrap()));
                    assert_eq!(ke.text.as_deref(), Some(ch));
                    assert_eq!(ke.modifiers, Modifiers::none());
                }
                other => panic!("text-only input {ch:?} was dropped: {other:?}"),
            }
        }
        // The release carries no text and a key with no text is still ignored.
        for (text, state) in [(None, ElementState::Released), (None, ElementState::Pressed)] {
            assert_eq!(
                translate_winit_key_event_for_platform(
                    &packet,
                    no_physical,
                    text,
                    state,
                    Modifiers::none(),
                    false
                ),
                None
            );
        }
        // Text-only input with Ctrl held is not turned into a shortcut.
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        assert_eq!(
            translate_winit_key_event_for_platform(
                &packet,
                no_physical,
                Some("a"),
                ElementState::Pressed,
                ctrl,
                false
            ),
            None
        );
    }

    #[test]
    fn test_input_coalescer_collapses_cursor_scroll_and_resize() {
        let mut coalescer = InputCoalescer::default();
        assert!(coalescer.is_empty());

        // Rapid cursor moves collapse to latest position
        coalescer.push_cursor_move(Point::new(10.0, 20.0));
        coalescer.push_cursor_move(Point::new(30.0, 40.0));
        coalescer.push_cursor_move(Point::new(55.0, 65.0));
        assert_eq!(coalescer.take_cursor_move(), Some(Point::new(55.0, 65.0)));
        assert_eq!(coalescer.take_cursor_move(), None);

        // Rapid resizes collapse to latest physical dimensions
        coalescer.push_resize(1000, 700);
        coalescer.push_resize(1280, 800);
        assert_eq!(coalescer.take_resize(), Some((1280, 800)));
        assert_eq!(coalescer.take_resize(), None);

        // Same-modifier scroll burst accumulates deltas
        let no_mods = Modifiers::none();
        assert_eq!(
            coalescer.push_scroll(Point::new(100.0, 100.0), 0.0, -30.0, no_mods),
            None
        );
        assert_eq!(
            coalescer.push_scroll(Point::new(105.0, 110.0), 5.0, -45.0, no_mods),
            None
        );

        // Modifier change flushes previous scroll immediately so ordering is preserved
        let ctrl_mods = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let flushed = coalescer
            .push_scroll(Point::new(105.0, 110.0), 0.0, 60.0, ctrl_mods)
            .expect("modifier change must flush prior coalesced scroll");
        assert_eq!(flushed.position, Point::new(105.0, 110.0));
        assert!((flushed.delta_x - 5.0).abs() < 1e-4);
        assert!((flushed.delta_y - (-75.0)).abs() < 1e-4);
        assert_eq!(flushed.modifiers, no_mods);

        let remaining = coalescer.take_scroll().expect("new scroll must remain queued");
        assert!((remaining.delta_y - 60.0).abs() < 1e-4);
        assert_eq!(remaining.modifiers, ctrl_mods);
        assert!(coalescer.is_empty());
    }

    #[test]
    fn test_m1_2_translate_winit_key_altgr_option_and_normal_shortcuts() {
        let altgr = Modifiers {
            ctrl: true,
            alt: true,
            shift: false,
            meta: false,
        };
        let option = Modifiers {
            ctrl: false,
            alt: true,
            shift: false,
            meta: false,
        };
        let ctrl_only = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let cmd_only = Modifiers {
            meta: true,
            ..Modifiers::none()
        };

        // 1. Windows/Linux AltGr (`Ctrl+Alt` + printable text) emits text with ctrl/alt stripped
        for (ch, phys) in [
            ("@", WinitPhysicalKeyCode::KeyQ),
            ("€", WinitPhysicalKeyCode::KeyE),
            ("[", WinitPhysicalKeyCode::Digit8),
            ("]", WinitPhysicalKeyCode::Digit9),
            ("{", WinitPhysicalKeyCode::Digit7),
            ("}", WinitPhysicalKeyCode::Digit0),
            ("\\", WinitPhysicalKeyCode::Minus),
            ("|", WinitPhysicalKeyCode::Backslash),
            ("~", WinitPhysicalKeyCode::BracketRight),
            ("ą", WinitPhysicalKeyCode::KeyA),
            ("é", WinitPhysicalKeyCode::KeyE),
        ] {
            let ev = translate_winit_key_event_for_platform(
                &Key::Character(ch.into()),
                Some(PhysicalKey::Code(phys)),
                Some(ch),
                ElementState::Pressed,
                altgr,
                false,
            )
            .expect("AltGr printable char must produce KeyDown");
            match ev {
                InputEvent::KeyDown(ke) => {
                    assert_eq!(ke.text.as_deref(), Some(ch), "AltGr char '{ch}' text lost");
                    assert!(!ke.modifiers.ctrl, "AltGr char '{ch}' must clear ctrl");
                    assert!(!ke.modifiers.alt, "AltGr char '{ch}' must clear alt");
                    assert!(!ke.modifiers.meta);
                }
                other => panic!("expected KeyDown, got {other:?}"),
            }
        }

        // 2. macOS Option (`Alt` + printable text) emits text with alt stripped
        for (ch, phys) in [
            ("@", WinitPhysicalKeyCode::KeyL),
            ("€", WinitPhysicalKeyCode::KeyE),
            ("[", WinitPhysicalKeyCode::Digit5),
            ("]", WinitPhysicalKeyCode::Digit6),
            ("{", WinitPhysicalKeyCode::Digit8),
            ("}", WinitPhysicalKeyCode::Digit9),
            ("\\", WinitPhysicalKeyCode::Digit7),
            ("|", WinitPhysicalKeyCode::Digit7),
            ("~", WinitPhysicalKeyCode::KeyN),
            ("é", WinitPhysicalKeyCode::KeyE),
        ] {
            let ev = translate_winit_key_event_for_platform(
                &Key::Character(ch.into()),
                Some(PhysicalKey::Code(phys)),
                Some(ch),
                ElementState::Pressed,
                option,
                true,
            )
            .expect("macOS Option printable char must produce KeyDown");
            match ev {
                InputEvent::KeyDown(ke) => {
                    assert_eq!(ke.text.as_deref(), Some(ch), "Option char '{ch}' text lost");
                    assert!(!ke.modifiers.alt, "macOS Option char '{ch}' must clear alt");
                    assert!(!ke.modifiers.ctrl);
                    assert!(!ke.modifiers.meta);
                }
                other => panic!("expected KeyDown, got {other:?}"),
            }
        }

        // 3. Real shortcuts MUST remain shortcut chords with `text: None` and modifiers intact!
        // Ctrl+C (Windows/Linux & macOS)
        for is_macos in [false, true] {
            let ctrl_c = translate_winit_key_event_for_platform(
                &Key::Character("\u{3}".into()),
                Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyC)),
                Some("\u{3}"),
                ElementState::Pressed,
                ctrl_only,
                is_macos,
            )
            .unwrap();
            assert!(matches!(
                ctrl_c,
                InputEvent::KeyDown(KeyEvent {
                    key: KeyCode::Char('c'),
                    modifiers: Modifiers { ctrl: true, alt: false, meta: false, .. },
                    text: None,
                })
            ));
        }

        // Cmd+S (macOS)
        let cmd_s = translate_winit_key_event_for_platform(
            &Key::Character("s".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyS)),
            Some("s"),
            ElementState::Pressed,
            cmd_only,
            true,
        )
        .unwrap();
        assert!(matches!(
            cmd_s,
            InputEvent::KeyDown(KeyEvent {
                key: KeyCode::Char('s'),
                modifiers: Modifiers { meta: true, ctrl: false, alt: false, .. },
                text: None,
            })
        ));

        // Alt+F4 (Windows/Linux & macOS)
        for is_macos in [false, true] {
            let alt_f4 = translate_winit_key_event_for_platform(
                &Key::Named(NamedKey::F4),
                Some(PhysicalKey::Code(WinitPhysicalKeyCode::F4)),
                None,
                ElementState::Pressed,
                option,
                is_macos,
            )
            .unwrap();
            assert!(matches!(
                alt_f4,
                InputEvent::KeyDown(KeyEvent {
                    key: KeyCode::F4,
                    modifiers: Modifiers { alt: true, ctrl: false, meta: false, .. },
                    text: None,
                })
            ));
        }

        // Bare Alt+Z on Windows/Linux stays a shortcut (toggleWordWrap), NOT text!
        let win_alt_z = translate_winit_key_event_for_platform(
            &Key::Character("z".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyZ)),
            Some("z"),
            ElementState::Pressed,
            option,
            false,
        )
        .unwrap();
        assert!(matches!(
            win_alt_z,
            InputEvent::KeyDown(KeyEvent {
                key: KeyCode::Char('z'),
                modifiers: Modifiers { alt: true, ctrl: false, .. },
                text: None,
            })
        ));

        // Ctrl+Alt+B with no printable text (US layout toggleAuxiliaryBar) stays a shortcut!
        let ctrl_alt_b = translate_winit_key_event_for_platform(
            &Key::Character("b".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyB)),
            None,
            ElementState::Pressed,
            altgr,
            false,
        )
        .unwrap();
        assert!(matches!(
            ctrl_alt_b,
            InputEvent::KeyDown(KeyEvent {
                key: KeyCode::Char('b'),
                modifiers: Modifiers { ctrl: true, alt: true, .. },
                text: None,
            })
        ));

        // Cmd+Alt+F on macOS stays a shortcut even if text is passed
        let cmd_alt_f = translate_winit_key_event_for_platform(
            &Key::Character("f".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyF)),
            Some("ƒ"),
            ElementState::Pressed,
            Modifiers {
                meta: true,
                alt: true,
                ..Modifiers::none()
            },
            true,
        )
        .unwrap();
        assert!(matches!(
            cmd_alt_f,
            InputEvent::KeyDown(KeyEvent {
                modifiers: Modifiers { meta: true, alt: true, .. },
                text: None,
                ..
            })
        ));

        // When a platform reports base logical key ("q") alongside AltGr printable text ("@"),
        // both KeyCode::Char and text must reflect the produced symbol so all widgets insert it.
        let base_logical_altgr = translate_winit_key_event_for_platform(
            &Key::Character("q".into()),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyQ)),
            Some("@"),
            ElementState::Pressed,
            altgr,
            false,
        )
        .unwrap();
        assert!(matches!(
            base_logical_altgr,
            InputEvent::KeyDown(KeyEvent {
                key: KeyCode::Char('@'),
                modifiers: Modifiers { ctrl: false, alt: false, meta: false, .. },
                text: Some(ref t),
            }) if t == "@"
        ));

        // Unidentified logical key with AltGr printable text ("€") still emits the character
        let unid_altgr = translate_winit_key_event_for_platform(
            &Key::Unidentified(winit::keyboard::NativeKey::Unidentified),
            Some(PhysicalKey::Code(WinitPhysicalKeyCode::KeyE)),
            Some("€"),
            ElementState::Pressed,
            altgr,
            false,
        )
        .unwrap();
        assert!(matches!(
            unid_altgr,
            InputEvent::KeyDown(KeyEvent {
                key: KeyCode::Char('€'),
                modifiers: Modifiers { ctrl: false, alt: false, meta: false, .. },
                text: Some(ref t),
            }) if t == "€"
        ));
    }

    #[test]
    fn test_m1_4a_verify_live_swapchain_frame_rejects_unhealthy_empty_and_diverged_frames() {
        let good_stats = RenderFrameStats {
            quad_count: 42,
            shadow_count: 2,
            glyph_count: 120,
            draw_calls: 6,
            scissor_changes: 4,
            atlas_resets: 0,
            skipped_clipped: 0,
            ..Default::default()
        };
        let good_live = SwapchainFrameReport {
            healthy: true,
            physical_width: 2,
            physical_height: 2,
            presented_frames: 10,
            stats: good_stats,
        };
        // Non-flat 2x2 RGBA image (16 bytes)
        let non_flat_rgba = [
            30, 30, 30, 255, 255, 255, 255, 255, 30, 30, 30, 255, 0, 122, 204, 255,
        ];
        assert!(verify_live_swapchain_frame(good_live, good_stats, &non_flat_rgba).is_ok());

        // Rejects unhealthy swapchain
        let mut unhealthy = good_live;
        unhealthy.healthy = false;
        assert!(verify_live_swapchain_frame(unhealthy, good_stats, &non_flat_rgba).is_err());

        // Rejects 0 presented swapchain frames
        let mut zero_frames = good_live;
        zero_frames.presented_frames = 0;
        assert!(verify_live_swapchain_frame(zero_frames, good_stats, &non_flat_rgba).is_err());

        // Rejects empty draw stats on live swapchain
        let mut no_glyphs = good_live;
        no_glyphs.stats.glyph_count = 0;
        assert!(verify_live_swapchain_frame(no_glyphs, no_glyphs.stats, &non_flat_rgba).is_err());

        // Rejects readback divergence from live swapchain stats
        let mut diverged = good_stats;
        diverged.quad_count += 1;
        assert!(verify_live_swapchain_frame(good_live, diverged, &non_flat_rgba).is_err());

        // Rejects flat color image
        let flat_rgba = [30u8, 30, 30, 255].repeat(4);
        assert!(verify_live_swapchain_frame(good_live, good_stats, &flat_rgba).is_err());
    }

    #[test]
    fn test_menu_sync_state_key_tracks_word_wrap_minimap_sticky_scroll_and_recent_workspaces() {
        let ctx = RustCodeContext::new();
        let mut win = ctx.create_window();
        win.open_file("untitled:note.rs", "note.rs", "fn main() {}\n", false);

        let rev_before = win.config.revision();
        let k0 = menu_sync_state_key(&win);

        // Toggle active editor word_wrap directly (like Alt+Z, without bumping config.revision()).
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.word_wrap = if ed.word_wrap == rustcode_editor::view::WordWrapMode::Off {
                rustcode_editor::view::WordWrapMode::On
            } else {
                rustcode_editor::view::WordWrapMode::Off
            };
        }
        assert_eq!(win.config.revision(), rev_before);
        let k_wrap = menu_sync_state_key(&win);
        assert_ne!(k0, k_wrap, "toggling active editor word_wrap must change menu_sync_state_key");

        // Toggle active editor minimap_enabled directly.
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.minimap_enabled = !ed.minimap_enabled;
        }
        let k_minimap = menu_sync_state_key(&win);
        assert_ne!(
            k_wrap, k_minimap,
            "toggling active editor minimap_enabled must change menu_sync_state_key"
        );

        // Toggle active editor sticky_scroll_enabled directly.
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.sticky_scroll_enabled = !ed.sticky_scroll_enabled;
        }
        let k_sticky = menu_sync_state_key(&win);
        assert_ne!(
            k_minimap, k_sticky,
            "toggling active editor sticky_scroll_enabled must change menu_sync_state_key"
        );

        // Change activity bar location.
        win.view
            .layout
            .mutate(|l| l.activity_bar_location = ActivityBarLocation::Hidden);
        let k_act = menu_sync_state_key(&win);
        assert_ne!(
            k_sticky, k_act,
            "changing activity_bar_location must change menu_sync_state_key"
        );

        // Add a recent workspace to StorageBackend.
        let recent_dir = std::env::temp_dir().join("rustcode_menu_key_recent_ws");
        win.storage_backend
            .add_recent_workspace(&recent_dir)
            .unwrap();
        let k_recent = menu_sync_state_key(&win);
        assert_ne!(
            k_act, k_recent,
            "adding a recent workspace must change menu_sync_state_key"
        );
    }

    #[test]
    fn test_auxiliary_snapshot_collection_includes_split_editors_and_untitled_buffers() {
        let ctx = RustCodeContext::new();
        let mut win = ctx.create_window();

        // Clean non-empty untitled buffer must still be captured (not lost on move/reattach).
        win.open_file("untitled:scratch", "scratch", "draft notes\n", false);
        assert!(
            !win.view
                .editor_area
                .any_editor_for_uri("untitled:scratch")
                .unwrap()
                .is_dirty(),
            "freshly opened untitled buffer starts clean"
        );

        // Also place a dirty editor in `split_editors` (secondary editor group).
        let split_uri = "file:///split_only.rs".to_string();
        let mut tmp_win = ctx.create_window();
        tmp_win.open_file(&split_uri, "split_only.rs", "original", false);
        let mut split_ed = tmp_win
            .view
            .editor_area
            .editors
            .remove(&split_uri)
            .expect("open_file must create an EditorView with an attached TextDocument");
        *split_ed.buffer.write() = rustcode_editor::PieceTable::from_str("edited in split");
        if let Some(doc) = &split_ed.document {
            let mut d = doc.write();
            d.version_id = d.version_id.wrapping_add(1);
            d.is_dirty = true;
        }
        split_ed.set_primary_position(rustcode_editor::Position::new(0, 6));
        win.view
            .editor_area
            .split_editors
            .insert((2, split_uri.clone()), split_ed);

        let snapshots = collect_editor_area_snapshots(&win.view.editor_area);
        let untitled_snap = snapshots
            .iter()
            .find(|(u, _, _, _)| u == "untitled:scratch")
            .expect("clean non-empty untitled buffer must be captured");
        assert_eq!(untitled_snap.1, "draft notes\n");
        assert!(!untitled_snap.3);

        let split_snap = snapshots
            .iter()
            .find(|(u, _, _, _)| u == &split_uri)
            .expect("dirty editor in split_editors must be captured");
        assert_eq!(split_snap.1, "edited in split");
        assert_eq!(split_snap.2, rustcode_editor::Position::new(0, 6));
        assert!(split_snap.3);

        // Verify `apply_snapshot_to_editor_area` restores text, cursor, and dirty state cleanly.
        let mut dst = ctx.create_window();
        dst.open_file(&split_uri, "split_only.rs", "stale disk content", false);
        apply_snapshot_to_editor_area(
            &mut dst.view.editor_area,
            &split_uri,
            &split_snap.1,
            split_snap.2,
            split_snap.3,
        );
        let restored = dst
            .view
            .editor_area
            .any_editor_for_uri(&split_uri)
            .unwrap();
        assert_eq!(restored.text(), "edited in split");
        assert_eq!(restored.primary_position(), rustcode_editor::Position::new(0, 6));
        assert!(restored.is_dirty());
    }

    #[test]
    fn test_golden_file_name_normalization_and_validation() {
        assert_eq!(golden_file_name("editor").unwrap(), "editor.png");
        assert_eq!(golden_file_name("editor.png").unwrap(), "editor.png");
        assert_eq!(golden_file_name("  no-sidebar  ").unwrap(), "no-sidebar.png");
        assert!(golden_file_name("").is_err());
        assert!(golden_file_name("../escape").is_err());
        assert!(golden_file_name("nested/path").is_err());
        assert!(golden_file_name("nested\\path").is_err());
    }
}
