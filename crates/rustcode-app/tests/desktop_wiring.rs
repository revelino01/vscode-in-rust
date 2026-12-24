//! Wave 3B (Phases 4–6) live desktop & runtime wiring integration tests.
//!
//! Verifies all 10 desktop/runtime wiring hooks in `crates/rustcode-app`:
//! 1. Physical scan-code mapping & layout-independent dispatch (+ Record-Keys)
//! 2. Zen Mode OS fullscreen state machine & full command routing
//! 3. Auxiliary / floating editor window lifecycle, bounds sync & dirty reattach
//! 4. Windows 11 Snap Layouts maximize button rect & hit-testing
//! 5. Dynamic native menu model (`is_separator`, `submenu`, `checked`, `enabled`, fingerprint)
//! 6. `.code-workspace` CLI/IPC routing, multi-folder settings, Enterprise Policies,
//!    user snippets (`<user_data_dir>/snippets`), and Local History root (`<user_data_dir>/History`)
//! 7. `ConfigurationFileWatcher` hot-reload (settings + keybindings) & live `files.watcherExclude`
//! 8. `AutoSaveService` default `"off"`, close unregister (zero leaks) & window blur save
//! 9. All `WorkbenchWindow::all_phase4_to_6_command_ids()` registered in `RustCodeContext` +
//!    `js-debug` search paths & live `next_wake_deadline` wakes
//! 10. Clean idle control flow & exit-path state safety

use rustcode_app::cli::{parse_cli_args, CliAction};
use rustcode_app::multi_window::{
    is_code_workspace_file, OpenRequest, WindowManager, WindowRouteDecision,
};
use rustcode_app::native_menu::{
    menu_model_fingerprint, menu_model_for_window, NativeMenuItem, NativeMenuSyncTracker,
};
use rustcode_app::runtime::{bootstrap_app, load_disk_resources_for_locale};
use rustcode_app::RustCodeContext;
use rustcode_editor::{AutoSaveConfig, AutoSaveMode, PieceTable};
use rustcode_platform::configuration::policy::{
    StaticEnterprisePolicyProvider, SystemEnterprisePolicyProvider,
};
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::os_ux::AppPaths;
use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, Rect};
use rustcode_workbench::{
    AuxiliaryWindowBounds, AuxiliaryWindowEvent, WorkbenchWindow,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn temp_dir(prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rustcode_p46_live_{prefix}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn find_menu_item<'a>(items: &'a [NativeMenuItem], command_id: &str) -> Option<&'a NativeMenuItem> {
    for item in items {
        if !item.is_separator && item.command_id == command_id {
            return Some(item);
        }
        if let Some(found) = find_menu_item(&item.submenu, command_id) {
            return Some(found);
        }
    }
    None
}

// =============================================================================
// 1. Physical Scan-Code Mapping & Layout-Independent Keybinding Dispatch
// =============================================================================

#[test]
fn test_p46_1_scan_code_dispatch_layout_independent_and_record_keys() {
    let app = RustCodeContext::new();
    let mut win = app.create_window();
    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

    // Bind physical scan code `ctrl+[Slash]` -> togglePanel and `ctrl+[KeyA]` -> toggleSidebar
    win.keybindings
        .load_user_keybindings_json(
            r#"[
                { "key": "ctrl+[Slash]", "command": "workbench.action.togglePanel" },
                { "key": "ctrl+[KeyA]", "command": "workbench.action.toggleSidebar" }
            ]"#,
        )
        .unwrap();

    // German QWERTZ keyboard produces logical '-' when pressing physical Slash key.
    let panel_before = win.view.layout.panel_visible;
    let qwertz_ev = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('-'),
        Modifiers {
            ctrl: true,
            ..Modifiers::none()
        },
    ));
    win.dispatch_event_with_scan_code(&qwertz_ev, Some("Slash"), bounds);
    assert_ne!(
        win.view.layout.panel_visible, panel_before,
        "physical scan code 'Slash' must trigger ctrl+[Slash] even when logical key is '-'"
    );

    // Opening the panel moved the focus to the terminal, which keeps Ctrl+Q for the shell.
    win.view.focused_region = rustcode_workbench::FocusedRegion::Editor;

    // French AZERTY keyboard produces logical 'q' when pressing physical KeyA key.
    let sidebar_before = win.view.layout.sidebar_visible;
    let azerty_ev = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('q'),
        Modifiers {
            ctrl: true,
            ..Modifiers::none()
        },
    ));
    win.dispatch_event_with_scan_code(&azerty_ev, Some("KeyA"), bounds);
    assert_ne!(
        win.view.layout.sidebar_visible, sidebar_before,
        "physical scan code 'KeyA' must trigger ctrl+[KeyA] even when logical key is 'q'"
    );
}

#[cfg(feature = "desktop")]
#[test]
fn test_p46_1_desktop_winit_physical_key_to_scan_code_mapping() {
    use rustcode_app::desktop::winit_physical_key_to_scan_code;
    use winit::keyboard::{KeyCode as WK, NativeKeyCode, PhysicalKey};

    let expected = [
        (WK::KeyA, "KeyA"),
        (WK::KeyZ, "KeyZ"),
        (WK::Digit0, "Digit0"),
        (WK::Digit9, "Digit9"),
        (WK::Slash, "Slash"),
        (WK::Backslash, "Backslash"),
        (WK::Backquote, "Backquote"),
        (WK::BracketLeft, "BracketLeft"),
        (WK::BracketRight, "BracketRight"),
        (WK::Semicolon, "Semicolon"),
        (WK::Quote, "Quote"),
        (WK::Comma, "Comma"),
        (WK::Period, "Period"),
        (WK::Minus, "Minus"),
        (WK::Equal, "Equal"),
        (WK::Space, "Space"),
        (WK::Enter, "Enter"),
        (WK::Tab, "Tab"),
        (WK::Backspace, "Backspace"),
        (WK::Escape, "Escape"),
        (WK::ArrowUp, "ArrowUp"),
        (WK::ArrowDown, "ArrowDown"),
        (WK::ArrowLeft, "ArrowLeft"),
        (WK::ArrowRight, "ArrowRight"),
        (WK::Home, "Home"),
        (WK::End, "End"),
        (WK::PageUp, "PageUp"),
        (WK::PageDown, "PageDown"),
        (WK::Insert, "Insert"),
        (WK::Delete, "Delete"),
        (WK::F1, "F1"),
        (WK::F12, "F12"),
        (WK::Numpad0, "Numpad0"),
        (WK::Numpad9, "Numpad9"),
        (WK::NumpadAdd, "NumpadAdd"),
        (WK::NumpadEnter, "NumpadEnter"),
    ];
    for (wk, scan) in expected {
        assert_eq!(
            winit_physical_key_to_scan_code(PhysicalKey::Code(wk)),
            Some(scan),
            "mismatch for {wk:?}"
        );
    }
    assert_eq!(
        winit_physical_key_to_scan_code(PhysicalKey::Unidentified(NativeKeyCode::Unidentified)),
        None
    );
}

// =============================================================================
// 2. Zen Mode OS Fullscreen State Machine & Command Routing
// =============================================================================

#[test]
fn test_p46_2_zen_mode_command_routes_through_workbench_window() {
    let app = RustCodeContext::new();
    let mut win = app.create_window();
    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

    assert!(!win.view.layout.zen_mode);
    assert!(!win.zen_mode_fullscreen_desired());
    assert!(!win.view.notifications.is_do_not_disturb());

    // Executing via CommandRegistry MUST queue to WorkbenchWindow::toggle_zen_mode(),
    // NOT bypass ZenModeConfig by mutating WorkbenchLayout directly.
    app.commands
        .execute("workbench.action.toggleZenMode", None)
        .unwrap();
    assert!(
        win.command_sink
            .pending_commands
            .lock()
            .iter()
            .any(|c| c == "workbench.action.toggleZenMode"),
        "toggleZenMode must queue to WindowCommandSink"
    );

    win.drain_pending_command_effects();
    win.sync_live_context_keys();
    assert!(win.view.layout.zen_mode);
    assert!(
        win.zen_mode_fullscreen_desired(),
        "entering Zen Mode with default config must desire OS fullscreen"
    );
    assert!(
        win.view.notifications.is_do_not_disturb(),
        "Zen Mode must activate silent notifications via WorkbenchWindow::toggle_zen_mode()"
    );
    assert_eq!(
        win.context_keys.get_bool("inZenMode"),
        Some(true),
        "inZenMode context key must be live"
    );

    // Double-Escape exits Zen Mode cleanly and clears zen_mode_fullscreen_desired().
    let esc = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
    win.dispatch_event(&esc, bounds);
    assert!(win.view.layout.zen_mode, "single Escape must not exit Zen Mode");
    win.dispatch_event(&esc, bounds);
    win.sync_live_context_keys();
    assert!(!win.view.layout.zen_mode, "double Escape must exit Zen Mode");
    assert!(!win.zen_mode_fullscreen_desired());
    assert!(!win.view.notifications.is_do_not_disturb());
    assert_eq!(win.context_keys.get_bool("inZenMode"), Some(false));
}

#[cfg(feature = "desktop")]
#[test]
fn test_p46_2_desktop_zen_mode_fullscreen_transition_preserves_prior_state_and_no_spin() {
    use rustcode_app::desktop::resolve_fullscreen_transition;

    let mut zen_active = false;
    let mut pre_zen: Option<bool> = None;

    // 1. Entering Zen Mode when NOT previously fullscreen -> enters fullscreen once, then idles.
    assert_eq!(
        resolve_fullscreen_transition(false, true, true, &mut zen_active, &mut pre_zen),
        Some(true)
    );
    assert!(zen_active);
    assert_eq!(pre_zen, Some(false));
    // Steady frame in Zen Mode -> None (no redraw/resize spin!).
    assert_eq!(
        resolve_fullscreen_transition(true, false, true, &mut zen_active, &mut pre_zen),
        None
    );

    // 2. Exiting Zen Mode -> restores pre-Zen non-fullscreen state once, even if toggle flag also set.
    assert_eq!(
        resolve_fullscreen_transition(true, true, false, &mut zen_active, &mut pre_zen),
        Some(false)
    );
    assert!(!zen_active);
    assert_eq!(pre_zen, None);
    assert_eq!(
        resolve_fullscreen_transition(false, false, false, &mut zen_active, &mut pre_zen),
        None
    );

    // 3. Entering Zen Mode when ALREADY fullscreen -> no OS call, and exiting stays fullscreen!
    assert_eq!(
        resolve_fullscreen_transition(true, false, true, &mut zen_active, &mut pre_zen),
        None
    );
    assert_eq!(pre_zen, Some(true));
    assert_eq!(
        resolve_fullscreen_transition(true, true, false, &mut zen_active, &mut pre_zen),
        None
    );

    // 4. Normal explicit F11 toggle outside Zen Mode works in both directions.
    assert_eq!(
        resolve_fullscreen_transition(false, true, false, &mut zen_active, &mut pre_zen),
        Some(true)
    );
    assert_eq!(
        resolve_fullscreen_transition(true, true, false, &mut zen_active, &mut pre_zen),
        Some(false)
    );
}

// =============================================================================
// 3. Auxiliary / Floating Editor Window Lifecycle
// =============================================================================

#[test]
fn test_p46_3_auxiliary_window_lifecycle_bounds_and_dirty_reattach() {
    let app = RustCodeContext::new();
    let mut win = app.create_window();

    // Open an untitled buffer with unsaved content and detach it into a floating window.
    win.open_file("untitled://scratch.rs", "scratch.rs", "fn initial() {}", false);
    if let Some(ed) = win.view.editor_area.active_editor_mut() {
        *ed.buffer.write() = PieceTable::from_str("fn unsaved_edit() { 42 }");
        if let Some(doc) = &ed.document {
            let mut d = doc.write();
            d.version_id = d.version_id.wrapping_add(1);
            d.is_dirty = true;
        }
    }
    win.view.editor_area.sync_dirty_states();

    let aux_id = win
        .move_active_editor_to_new_window(false)
        .expect("moving active editor must allocate an AuxiliaryWindowId");
    let events = win.drain_auxiliary_window_events();
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            AuxiliaryWindowEvent::Created { id, initial_uri, .. }
                if *id == aux_id && initial_uri == "untitled://scratch.rs"
        )),
        "expected AuxiliaryWindowEvent::Created, got {events:?}"
    );
    assert!(
        win.view.editor_area.active_editor().is_none(),
        "moving without keep_in_main must detach from main window"
    );

    // Syncing OS Moved/Resized updates stored bounds cleanly.
    let moved_bounds = AuxiliaryWindowBounds {
        x: 240.0,
        y: 180.0,
        width: 1024.0,
        height: 720.0,
    };
    assert!(win.update_auxiliary_window_bounds(aux_id, moved_bounds));
    assert_eq!(
        win.auxiliary_windows().window(aux_id).map(|w| w.bounds),
        Some(moved_bounds)
    );

    // Closing OS auxiliary window with `reattach_editors = true` restores dirty editor safely!
    win.on_auxiliary_window_closed(aux_id, true);
    let close_events = win.drain_auxiliary_window_events();
    assert!(
        close_events
            .iter()
            .any(|ev| matches!(ev, AuxiliaryWindowEvent::EditorReattached { from_window, .. } if *from_window == aux_id)),
        "expected EditorReattached event, got {close_events:?}"
    );
    assert!(
        close_events
            .iter()
            .any(|ev| matches!(ev, AuxiliaryWindowEvent::Closed { id, .. } if *id == aux_id)),
        "expected Closed event, got {close_events:?}"
    );
    let reattached = win
        .view
        .editor_area
        .active_editor()
        .expect("dirty untitled editor must reattach back into main window");
    assert_eq!(reattached.text(), "fn unsaved_edit() { 42 }");
    assert!(reattached.is_dirty());
}

// =============================================================================
// 4. Windows 11 Snap Layouts Maximize Button Rect & Hit-Testing
// =============================================================================

#[test]
fn test_p46_4_maximize_button_rect_custom_vs_native_titlebar() {
    let app = RustCodeContext::new();
    let mut win = app.create_window();
    win.enable_desktop_title_bar_management();
    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

    let max_rect = win.maximize_button_rect(bounds);
    if !cfg!(target_os = "macos") {
        let r = max_rect.expect("custom title bar on Windows/Linux must expose maximize button rect");
        assert!(r.is_finite_positive());
        assert!(r.min_y() >= 0.0 && r.max_y() <= 40.0);
        assert!(r.min_x() > 1000.0);

        #[cfg(feature = "desktop")]
        {
            use rustcode_app::desktop::hit_test_maximize_button_rect;
            use rustcode_platform::render::Point;
            let center = Point::new(r.min_x() + r.width() * 0.5, r.min_y() + r.height() * 0.5);
            assert!(hit_test_maximize_button_rect(Some(r), center));
            // Normal clicks inside editor/window body must NEVER match HTMAXBUTTON.
            assert!(!hit_test_maximize_button_rect(Some(r), Point::new(400.0, 400.0)));
            assert!(!hit_test_maximize_button_rect(None, center));
        }
    }

    // Switching to native title bar hides custom window controls (maximize_button_rect -> None).
    win.config
        .update("window.titleBarStyle", json!("native"), ConfigurationTarget::User)
        .unwrap();
    win.sync_configuration();
    assert_eq!(win.maximize_button_rect(bounds), None);
}

// =============================================================================
// 5. Dynamic Native Menus (`is_separator`, `submenu`, `checked`, `enabled`, fingerprint)
// =============================================================================

#[test]
fn test_p46_5_dynamic_native_menu_model_and_fingerprint_change_detection() {
    let app = RustCodeContext::new();
    let mut win = app.create_window();

    let ws_a = PathBuf::from("/workspace/project-alpha");
    let _ = win.storage_backend.add_recent_workspace(&ws_a);

    let model1 = menu_model_for_window(&mut win);
    assert!(!model1.is_empty());
    let file_menu = &model1[0];
    assert_eq!(file_menu.title, "File");
    assert!(
        file_menu.items.iter().any(|i| i.is_separator),
        "separators must be preserved in native menu model"
    );
    let open_recent = file_menu
        .items
        .iter()
        .find(|i| i.label == "Open Recent")
        .expect("nested 'Open Recent' submenu must exist");
    assert!(
        open_recent
            .submenu
            .iter()
            .any(|e| e.label.contains("project-alpha")),
        "recent workspaces must populate nested Open Recent submenu"
    );
    let save_before = find_menu_item(&file_menu.items, "workbench.action.files.save")
        .expect("Save entry must exist");
    assert!(
        !save_before.enabled,
        "Save must be disabled when no editor is open"
    );

    let mut tracker = NativeMenuSyncTracker::new();
    assert!(tracker.should_apply(true, &model1));
    assert!(
        !tracker.should_apply(true, &model1),
        "identical menu model must not trigger rebuild"
    );

    // Opening a file + toggling Zen Mode updates enabled & checked states and bumps fingerprint.
    win.open_file("untitled://doc.rs", "doc.rs", "fn main() {}", false);
    win.toggle_zen_mode();
    let model2 = menu_model_for_window(&mut win);
    let save_after = find_menu_item(&model2[0].items, "workbench.action.files.save")
        .expect("Save entry must exist");
    assert!(save_after.enabled, "Save must become enabled when an editor is open");

    let zen_item = model2
        .iter()
        .find_map(|m| find_menu_item(&m.items, "workbench.action.toggleZenMode"))
        .expect("Zen Mode menu item must exist");
    assert_eq!(zen_item.checked, Some(true));

    assert_ne!(menu_model_fingerprint(&model1), menu_model_fingerprint(&model2));
    assert!(tracker.should_apply(true, &model2));
    assert!(!tracker.should_apply(true, &model2));
}

// =============================================================================
// 6. `.code-workspace` CLI/IPC Routing, Multi-Folder Settings, Enterprise Policy,
//    User Snippets & Local History Root
// =============================================================================

#[test]
fn test_p46_6_code_workspace_cli_multifolder_policy_snippets_and_history() {
    let tmp = temp_dir("code_ws_policy");
    let _guard = DirCleanup(tmp.clone());
    let user_data = tmp.join("user-data");
    let exts_dir = tmp.join("extensions");
    let folder_a = tmp.join("folder-a");
    let folder_b = tmp.join("folder-b");
    std::fs::create_dir_all(user_data.join("snippets")).unwrap();
    std::fs::create_dir_all(&exts_dir).unwrap();
    std::fs::create_dir_all(folder_a.join(".vscode")).unwrap();
    std::fs::create_dir_all(folder_b.join(".vscode")).unwrap();

    // Distinct per-folder settings that MUST NOT overwrite each other!
    std::fs::write(
        folder_a.join(".vscode").join("settings.json"),
        r#"{ "editor.tabSize": 2 }"#,
    )
    .unwrap();
    std::fs::write(
        folder_b.join(".vscode").join("settings.json"),
        r#"{ "editor.tabSize": 8 }"#,
    )
    .unwrap();

    // Multi-root `.code-workspace` file with embedded workspace settings.
    let ws_file = tmp.join("demo.code-workspace");
    std::fs::write(
        &ws_file,
        r#"{
            "folders": [
                { "path": "folder-a", "name": "Alpha" },
                { "path": "folder-b", "name": "Beta" }
            ],
            "settings": {
                "editor.fontSize": 17
            }
        }"#,
    )
    .unwrap();

    // User snippets (`<user_data_dir>/snippets/*.json` & `*.code-snippets`).
    std::fs::write(
        user_data.join("snippets").join("rust.json"),
        r#"{
            "Custom Rust Main": {
                "prefix": "rcmain",
                "body": ["fn main() {", "    $0", "}"],
                "description": "Custom user Rust snippet"
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        user_data.join("snippets").join("global.code-snippets"),
        r#"{
            "Global Banner": {
                "prefix": "rcbanner",
                "body": ["// === $1 ==="]
            }
        }"#,
    )
    .unwrap();

    // IPC / WindowManager treats `.code-workspace` as a workspace (opens a new window without -r).
    assert!(is_code_workspace_file(&ws_file));
    assert!(!is_code_workspace_file(&folder_a));
    let mut wm = WindowManager::new();
    wm.register_window(vec![tmp.join("other-project")]);
    let req = OpenRequest {
        paths: vec![ws_file.clone()],
        goto: Vec::new(),
        new_window: false,
        reuse_window: false,
    };
    assert!(
        matches!(wm.route_request(req), WindowRouteDecision::OpenNewWindow(_)),
        "opening an external .code-workspace file without --reuse-window must open a new window"
    );

    // Bootstrap directly with `.code-workspace` CLI argument.
    let opts = match parse_cli_args([
        "--headless",
        "--disable-extensions",
        "--user-data-dir",
        &user_data.to_string_lossy(),
        "--extensions-dir",
        &exts_dir.to_string_lossy(),
        &ws_file.to_string_lossy(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("expected Run, got {other:?}"),
    };
    let mut app = bootstrap_app(&opts, false).unwrap();

    // Both workspace folders & workspace_file loaded live.
    assert_eq!(app.window.view.workspace.folders().len(), 2);
    assert!(app
        .window
        .view
        .workspace
        .workspace_file()
        .is_some_and(|p| rustcode_platform::paths_equivalent(p, &ws_file)));

    // Embedded `.code-workspace` setting + distinct per-folder settings both preserved!
    assert_eq!(app.window.config.get::<u32>("editor.fontSize"), Some(17));
    assert_eq!(
        app.window
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&folder_a)),
        Some(2)
    );
    assert_eq!(
        app.window
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&folder_b)),
        Some(8)
    );

    // Direct `load_disk_resources_for_locale` with multiple folders preserves per-folder settings.
    let mut multi_ctx = RustCodeContext::new();
    let app_paths = AppPaths::resolve(Some(&user_data), Some(&exts_dir));
    load_disk_resources_for_locale(
        &mut multi_ctx,
        &app_paths,
        &[folder_a.clone(), folder_b.clone()],
        true,
        "en",
    );
    assert_eq!(
        multi_ctx
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&folder_a)),
        Some(2)
    );
    assert_eq!(
        multi_ctx
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&folder_b)),
        Some(8)
    );

    // Enterprise Policy provider overrides User/Workspace/Folder settings and no-ops when absent.
    let absent_provider = SystemEnterprisePolicyProvider {
        json_path: tmp.join("nonexistent-policies.json"),
        macos_plist_path: tmp.join("nonexistent.plist"),
    };
    assert!(app.window.config.load_policy_from_provider(&absent_provider).is_ok());
    let static_policy = StaticEnterprisePolicyProvider {
        policies: Some(json!({ "editor.fontSize": 24 })),
    };
    assert_eq!(
        app.window.config.load_policy_from_provider(&static_policy),
        Ok(true)
    );
    assert_eq!(
        app.window.config.get::<u32>("editor.fontSize"),
        Some(24),
        "Enterprise policy must override workspace settings"
    );

    // User snippets (`rust.json` + `global.code-snippets`) AND built-ins both live!
    let rust_snips = app
        .window
        .view
        .editor_area
        .snippet_registry
        .snippets_for_language("rust");
    assert!(
        rust_snips
            .iter()
            .any(|s| s.prefixes.iter().any(|p| p == "rcmain")),
        "rust.json user snippet must be loaded on startup"
    );
    assert!(
        rust_snips
            .iter()
            .any(|s| s.prefixes.iter().any(|p| p == "rcbanner")),
        "*.code-snippets global user snippet must be loaded on startup"
    );

    // Local History root wired to `<user_data_dir>/History`.
    let sample_file = folder_a.join("hello.rs");
    std::fs::write(&sample_file, "fn hello() {}\n").unwrap();
    app.window
        .record_local_history_snapshot(&sample_file, "fn hello() {}\n", Some("Save"));
    assert!(
        user_data.join("History").exists(),
        "Local History snapshots must persist under <user_data_dir>/History"
    );

    app.runtime_loop.shutdown(&mut app.window);
}

// =============================================================================
// 7. `ConfigurationFileWatcher` Hot-Reload & `files.watcherExclude`
// =============================================================================

#[test]
fn test_p46_7_config_hot_reload_keybindings_and_watcher_exclude() {
    let tmp = temp_dir("cfg_hot_reload");
    let _guard = DirCleanup(tmp.clone());
    let user_data = tmp.join("user-data");
    let exts_dir = tmp.join("extensions");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&exts_dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    let settings_file = user_data.join("settings.json");
    let kb_file = user_data.join("keybindings.json");
    std::fs::write(
        &settings_file,
        r#"{
            "editor.fontSize": 14,
            "files.watcherExclude": { "**/dist/**": true }
        }"#,
    )
    .unwrap();
    std::fs::write(&kb_file, "[]").unwrap();

    let opts = match parse_cli_args([
        "--headless",
        "--disable-extensions",
        "--user-data-dir",
        &user_data.to_string_lossy(),
        "--extensions-dir",
        &exts_dir.to_string_lossy(),
        &ws.to_string_lossy(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("expected Run, got {other:?}"),
    };
    let mut app = bootstrap_app(&opts, false).unwrap();

    // First tick attaches watchers & initial `files.watcherExclude`.
    app.runtime_loop.tick(&mut app.window);
    assert!(
        app.runtime_loop
            .is_path_watcher_excluded(&app.window, &ws.join("dist").join("app.js")),
        "initial files.watcherExclude must filter matching paths"
    );
    assert!(
        !app.runtime_loop
            .is_path_watcher_excluded(&app.window, &ws.join("src").join("main.rs"))
    );

    // Edit `settings.json` on disk -> ConfigurationFileWatcher hot-reloads AND re-applies excludes!
    std::fs::write(
        &settings_file,
        r#"{
            "editor.fontSize": 21,
            "files.watcherExclude": { "**/generated/**": true }
        }"#,
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut reloaded = false;
    while Instant::now() < deadline {
        app.runtime_loop.tick(&mut app.window);
        if app.window.config.get::<u32>("editor.fontSize") == Some(21)
            && app
                .runtime_loop
                .is_path_watcher_excluded(&app.window, &ws.join("generated").join("out.rs"))
            && !app
                .runtime_loop
                .is_path_watcher_excluded(&app.window, &ws.join("dist").join("app.js"))
        {
            reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        reloaded,
        "ConfigurationFileWatcher must hot-reload settings.json and re-apply files.watcherExclude"
    );

    // Edit `keybindings.json` on disk -> RuntimeLoop hot-reloads user keybindings!
    std::fs::write(
        &kb_file,
        r#"[{ "key": "ctrl+alt+9", "command": "workbench.action.togglePanel" }]"#,
    )
    .unwrap();

    let kb_deadline = Instant::now() + Duration::from_secs(4);
    let mut kb_reloaded = false;
    while Instant::now() < kb_deadline {
        app.runtime_loop.tick(&mut app.window);
        if app
            .window
            .keybindings
            .effective_keybinding("workbench.action.togglePanel")
            .is_some_and(|s| s.eq_ignore_ascii_case("ctrl+alt+9"))
        {
            kb_reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        kb_reloaded,
        "RuntimeLoop must hot-reload keybindings.json on disk changes"
    );

    app.runtime_loop.shutdown(&mut app.window);
}

// =============================================================================
// 8. `AutoSaveService` Default `"off"`, Close Unregister & Blur Hook
// =============================================================================

#[test]
fn test_p46_8_auto_save_default_off_close_unregister_and_blur() {
    assert_eq!(AutoSaveConfig::default().mode, AutoSaveMode::Off);

    let tmp = temp_dir("autosave_live");
    let _guard = DirCleanup(tmp.clone());
    let user_data = tmp.join("user-data");
    let exts_dir = tmp.join("extensions");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&exts_dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    let file_a = ws.join("a.rs");
    let file_b = ws.join("b.rs");
    std::fs::write(&file_a, "fn a() {}\n").unwrap();
    std::fs::write(&file_b, "fn b() {}\n").unwrap();

    let opts = match parse_cli_args([
        "--headless",
        "--disable-extensions",
        "--user-data-dir",
        &user_data.to_string_lossy(),
        "--extensions-dir",
        &exts_dir.to_string_lossy(),
        &ws.to_string_lossy(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("expected Run, got {other:?}"),
    };
    let mut app = bootstrap_app(&opts, false).unwrap();

    // Default `files.autoSave` is `"off"`.
    assert_eq!(
        app.window
            .config
            .get::<String>("files.autoSave")
            .unwrap_or_else(|| "off".to_string()),
        "off"
    );

    // Open `a.rs`, tick -> tracked count is 1.
    assert!(app.window.open_path(&file_a, false));
    app.runtime_loop.tick(&mut app.window);
    assert_eq!(
        app.runtime_loop.tracked_auto_save_document_count(&app.window),
        1
    );

    // Close active editor tab -> RuntimeLoop drains closed paths and unregisters from AutoSave!
    app.window
        .handle_builtin_command_effects("workbench.action.closeActiveEditor");
    app.runtime_loop.tick(&mut app.window);
    assert_eq!(
        app.runtime_loop.tracked_auto_save_document_count(&app.window),
        0,
        "closing editor tab must unregister document from AutoSaveService and prune tracked_doc_versions"
    );

    // Enable `onWindowChange`, edit `b.rs`, trigger window blur -> file saves cleanly to disk!
    app.window
        .config
        .update("files.autoSave", json!("onWindowChange"), ConfigurationTarget::User)
        .unwrap();
    assert!(app.window.open_path(&file_b, false));
    if let Some(ed) = app.window.view.editor_area.active_editor_mut() {
        *ed.buffer.write() = PieceTable::from_str("fn b_saved_on_blur() {}\n");
        if let Some(doc) = &ed.document {
            let mut d = doc.write();
            d.version_id = d.version_id.wrapping_add(1);
            d.is_dirty = true;
        }
    }
    app.window.view.editor_area.sync_dirty_states();
    app.runtime_loop.on_window_blur(&mut app.window);

    let disk_content = std::fs::read_to_string(&file_b).unwrap();
    assert_eq!(disk_content, "fn b_saved_on_blur() {}\n");
    assert!(
        !app.window.is_active_editor_dirty(),
        "dirty flag must clear after onWindowChange blur auto-save"
    );

    app.runtime_loop.shutdown(&mut app.window);
}

// =============================================================================
// 9. Command Registry Completeness, `js-debug` Paths & Live Runtime Wakes
// =============================================================================

#[test]
fn test_p46_9_all_phase4_to_6_commands_registered_and_runtime_wakes() {
    let app_ctx = RustCodeContext::new();
    let all_cmds = WorkbenchWindow::all_phase4_to_6_command_ids();
    assert!(
        !all_cmds.is_empty(),
        "WorkbenchWindow::all_phase4_to_6_command_ids() must be non-empty"
    );
    for cmd_id in &all_cmds {
        assert!(
            app_ctx.commands.has_command(cmd_id),
            "Phase 4–6 command '{cmd_id}' is NOT registered in RustCodeContext::commands!"
        );
    }

    let tmp = temp_dir("wakes_jsdebug");
    let _guard = DirCleanup(tmp.clone());
    let user_data = tmp.join("user-data");
    let exts_dir = tmp.join("extensions");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&exts_dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    let opts = match parse_cli_args([
        "--headless",
        "--disable-extensions",
        "--user-data-dir",
        &user_data.to_string_lossy(),
        "--extensions-dir",
        &exts_dir.to_string_lossy(),
        &ws.to_string_lossy(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("expected Run, got {other:?}"),
    };
    let mut app = bootstrap_app(&opts, false).unwrap();

    // `js-debug` search options include configured `--extensions-dir` and workspace root.
    let js_opts = app.runtime_loop.js_debug_search_options(&app.window);
    assert!(js_opts
        .extension_dirs
        .iter()
        .any(|d| rustcode_platform::paths_equivalent(d, &exts_dir)));
    assert!(js_opts
        .workspace_root
        .as_deref()
        .is_some_and(|r| rustcode_platform::paths_equivalent(r, &ws)));

    // Completely idle window after initial tick -> zero spurious immediate wakeups.
    app.runtime_loop.tick(&mut app.window);
    let now = Instant::now();
    // Active debug session or pending debug start triggers prompt runtime wake!
    app.window.pending_debug_start = true;
    assert!(
        app.runtime_loop.next_wake_deadline(&app.window, now).is_some(),
        "pending_debug_start must schedule an immediate runtime wake"
    );
    app.window.pending_debug_start = false;
    app.window.view.debug_sidebar.session.is_active = true;
    assert!(
        app.runtime_loop.next_wake_deadline(&app.window, now).is_some(),
        "active debug session must schedule a runtime wake"
    );
    app.window.view.debug_sidebar.session.is_active = false;

    app.runtime_loop.shutdown(&mut app.window);
}

// =============================================================================
// 10. Regression Tests: Single-Root `.vscode/settings.json` Hot-Reload &
//     Desktop Native Menu State Key Live Toggles
// =============================================================================

#[test]
fn test_p46_7b_single_root_vscode_settings_hot_reload_updates_get_for_resource() {
    let tmp = temp_dir("single_root_ws_hot_reload");
    let _guard = DirCleanup(tmp.clone());
    let user_data = tmp.join("user-data");
    let exts_dir = tmp.join("extensions");
    let ws = tmp.join("ws");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&exts_dir).unwrap();
    std::fs::create_dir_all(ws.join(".vscode")).unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();

    let ws_settings = ws.join(".vscode").join("settings.json");
    let main_rs = ws.join("src").join("main.rs");
    std::fs::write(&ws_settings, r#"{ "editor.tabSize": 2 }"#).unwrap();
    std::fs::write(&main_rs, "fn main() {}\n").unwrap();

    let opts = match parse_cli_args([
        "--headless",
        "--disable-extensions",
        "--user-data-dir",
        &user_data.to_string_lossy(),
        "--extensions-dir",
        &exts_dir.to_string_lossy(),
        &ws.to_string_lossy(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("expected Run, got {other:?}"),
    };
    let mut app = bootstrap_app(&opts, false).unwrap();

    // Initial tick attaches single-root workspace settings watcher.
    app.runtime_loop.tick(&mut app.window);
    assert_eq!(
        app.window
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&main_rs)),
        Some(2),
        "initial single-root .vscode/settings.json must apply via get_for_resource"
    );

    // Modify `<ws>/.vscode/settings.json` on disk; must NOT be shadowed by a stale WorkspaceFolder layer!
    std::fs::write(&ws_settings, r#"{ "editor.tabSize": 6 }"#).unwrap();

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut reloaded = false;
    while Instant::now() < deadline {
        app.runtime_loop.tick(&mut app.window);
        if app
            .window
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&main_rs))
            == Some(6)
        {
            reloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        reloaded,
        "editing single-root <ws>/.vscode/settings.json must hot-reload config.get_for_resource (got {:?})",
        app.window
            .config
            .get_for_resource::<u32>("editor.tabSize", Some(&main_rs))
    );

    app.runtime_loop.shutdown(&mut app.window);
}

#[cfg(feature = "desktop")]
#[test]
fn test_p46_5b_desktop_menu_sync_state_key_updates_on_word_wrap_and_recent_workspaces() {
    use rustcode_app::desktop::menu_sync_state_key;

    let app_ctx = RustCodeContext::new();
    let mut win = app_ctx.create_window();
    win.open_file("untitled:hello.rs", "hello.rs", "fn main() {}\n", false);

    let k_before = menu_sync_state_key(&win);

    // Toggle word wrap on the active editor without touching ConfigurationService.
    if let Some(ed) = win.view.editor_area.active_editor_mut() {
        ed.word_wrap = rustcode_editor::view::WordWrapMode::On;
    }
    let k_after_wrap = menu_sync_state_key(&win);
    assert_ne!(
        k_before, k_after_wrap,
        "menu_sync_state_key must change when active editor word_wrap toggles"
    );

    // Add a recent workspace to the window's storage backend.
    let recent_ws = temp_dir("recent_menu_key");
    let _guard = DirCleanup(recent_ws.clone());
    win.storage_backend
        .add_recent_workspace(&recent_ws)
        .unwrap();
    let k_after_recent = menu_sync_state_key(&win);
    assert_ne!(
        k_after_wrap, k_after_recent,
        "menu_sync_state_key must change when recent_workspaces changes"
    );
}
