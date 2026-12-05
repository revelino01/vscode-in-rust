//! Dynamic native application & window menu model (macOS `muda`, Windows Win32 `HMENU`,
//! and Linux native-style menu model synchronization).

use rustcode_platform::keybindings::KeybindingService;
use rustcode_workbench::titlebar::{MenuBarEntry, TitleBarView, TopLevelMenu};
use rustcode_workbench::WorkbenchWindow;

/// Menu item that saves state and ends the application.
pub const QUIT_COMMAND: &str = "workbench.action.quit";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeMenuItem {
    pub command_id: String,
    pub label: String,
    pub accelerator: Option<String>,
    pub is_separator: bool,
    pub submenu: Vec<NativeMenuItem>,
    pub checked: Option<bool>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeMenu {
    pub title: String,
    pub items: Vec<NativeMenuItem>,
}

/// Clauses that are always true in RustCode.
const ALWAYS_TRUE: [&str; 5] = [
    "!isIOS",
    "!isAuxiliaryWindowFocusedContext",
    "!isSessionsWindow",
    "!accessibilityHelpIsShown",
    "!accessibleViewIsShown",
];

/// A menu accelerator takes the key before the window sees it, so only bindings that
/// apply everywhere (single chord, no condition) get one.
fn accelerator(command_id: &str, keybindings: &KeybindingService) -> Option<String> {
    if command_id.is_empty() {
        return None;
    }
    if let Some(when) = keybindings.when_clause(command_id) {
        if !when
            .split("&&")
            .all(|part| ALWAYS_TRUE.contains(&part.trim()))
        {
            return None;
        }
    }
    keybindings
        .effective_keybinding(command_id)
        .filter(|chord| !chord.contains(' '))
}

fn convert_menu_entry(
    entry: &MenuBarEntry,
    keybindings: &KeybindingService,
) -> NativeMenuItem {
    if entry.is_separator {
        return NativeMenuItem {
            command_id: String::new(),
            label: String::new(),
            accelerator: None,
            is_separator: true,
            submenu: Vec::new(),
            checked: None,
            enabled: false,
        };
    }
    if !entry.submenu.is_empty() {
        return NativeMenuItem {
            command_id: entry.command_id.clone(),
            label: entry.label.clone(),
            accelerator: None,
            is_separator: false,
            submenu: entry
                .submenu
                .iter()
                .map(|child| convert_menu_entry(child, keybindings))
                .collect(),
            checked: entry.checked,
            enabled: entry.enabled,
        };
    }
    NativeMenuItem {
        command_id: entry.command_id.clone(),
        label: entry.label.clone(),
        accelerator: accelerator(&entry.command_id, keybindings),
        is_separator: false,
        submenu: Vec::new(),
        checked: entry.checked,
        enabled: entry.enabled,
    }
}

/// Build the full cross-platform native menu model from `TitleBarView` top-level menus,
/// recursively preserving separators, nested submenus, checkmarks, enabled states, and
/// global keyboard accelerators.
pub fn menu_model(menus: &[TopLevelMenu], keybindings: &KeybindingService) -> Vec<NativeMenu> {
    menus
        .iter()
        .map(|menu| NativeMenu {
            title: menu.label.clone(),
            items: menu
                .items
                .iter()
                .map(|item| convert_menu_entry(item, keybindings))
                .collect(),
        })
        .collect()
}

/// Synchronize `window`'s live title-bar menu state (checkmarks, enabled states, recent
/// workspaces, and keybindings) and construct the corresponding [`NativeMenu`] model.
pub fn menu_model_for_window(window: &mut WorkbenchWindow) -> Vec<NativeMenu> {
    let had_empty_menus = window.view.title_bar.menus.is_empty();
    if had_empty_menus {
        window.view.title_bar.menus = TitleBarView::default_menus();
    }
    window.sync_title_bar_menus();
    let model = menu_model(window.title_bar_menus(), &window.keybindings);
    if had_empty_menus {
        window.view.title_bar.menus.clear();
    }
    model
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
}

fn hash_item(hash: &mut u64, item: &NativeMenuItem) {
    fnv1a_update(hash, item.command_id.as_bytes());
    fnv1a_update(hash, item.label.as_bytes());
    fnv1a_update(
        hash,
        item.accelerator.as_deref().unwrap_or("").as_bytes(),
    );
    fnv1a_update(hash, &[u8::from(item.is_separator)]);
    fnv1a_update(
        hash,
        &[match item.checked {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        }],
    );
    fnv1a_update(hash, &[u8::from(item.enabled)]);
    fnv1a_update(hash, &(item.submenu.len() as u64).to_le_bytes());
    for child in &item.submenu {
        hash_item(hash, child);
    }
}

/// Deterministic structural fingerprint of a [`NativeMenu`] tree used to avoid rebuilding
/// native OS menus when nothing changed.
pub fn menu_model_fingerprint(model: &[NativeMenu]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_update(&mut hash, &(model.len() as u64).to_le_bytes());
    for menu in model {
        fnv1a_update(&mut hash, menu.title.as_bytes());
        fnv1a_update(&mut hash, &(menu.items.len() as u64).to_le_bytes());
        for item in &menu.items {
            hash_item(&mut hash, item);
        }
    }
    hash
}

/// Tracks active native-menu state and fingerprint so OS menus are only rebuilt on real
/// changes (never per-frame!).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NativeMenuSyncTracker {
    last_active: bool,
    last_fingerprint: Option<u64>,
}

impl NativeMenuSyncTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_fingerprint(&self) -> Option<u64> {
        self.last_fingerprint
    }

    /// Returns `true` when the OS menu should be installed/rebuilt or detached.
    pub fn should_apply(&mut self, active: bool, model: &[NativeMenu]) -> bool {
        if !active {
            let was_active = self.last_active;
            self.last_active = false;
            self.last_fingerprint = None;
            return was_active;
        }
        let fp = menu_model_fingerprint(model);
        if !self.last_active || self.last_fingerprint != Some(fp) {
            self.last_active = true;
            self.last_fingerprint = Some(fp);
            true
        } else {
            false
        }
    }
}

/// Install `model` as the macOS application menu. `on_command` receives the chosen command id.
/// Must run on the main thread once the application is up; keep the returned menu alive.
#[cfg(all(target_os = "macos", feature = "desktop"))]
fn append_muda_items(
    parent: &muda::Submenu,
    items: &[NativeMenuItem],
) -> muda::Result<()> {
    use muda::{CheckMenuItem, MenuItem, PredefinedMenuItem, Submenu};

    for item in items {
        if item.is_separator {
            parent.append(&PredefinedMenuItem::separator())?;
        } else if !item.submenu.is_empty() {
            let nested = Submenu::new(&item.label, item.enabled);
            append_muda_items(&nested, &item.submenu)?;
            parent.append(&nested)?;
        } else if let Some(checked) = item.checked {
            parent.append(&CheckMenuItem::with_id(
                item.command_id.as_str(),
                &item.label,
                item.enabled,
                checked,
                item.accelerator.as_deref().and_then(|a| a.parse().ok()),
            ))?;
        } else {
            parent.append(&MenuItem::with_id(
                item.command_id.as_str(),
                &item.label,
                item.enabled,
                item.accelerator.as_deref().and_then(|a| a.parse().ok()),
            ))?;
        }
    }
    Ok(())
}

/// Install or refresh `model` as the macOS application menu. `on_command` receives the chosen
/// command id. Must run on the main thread; keep the returned menu alive.
#[cfg(all(target_os = "macos", feature = "desktop"))]
pub fn install(
    model: &[NativeMenu],
    on_command: impl Fn(String) + Send + Sync + 'static,
) -> muda::Result<muda::Menu> {
    use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    let menu = Menu::new();
    // The first submenu is the application menu.
    let app = Submenu::new("RustCode", true);
    app.append(&PredefinedMenuItem::about(None, None))?;
    app.append(&PredefinedMenuItem::separator())?;
    app.append(&MenuItem::with_id(
        "workbench.action.openSettings",
        "Settings...",
        true,
        "Cmd+,".parse().ok(),
    ))?;
    app.append(&PredefinedMenuItem::separator())?;
    app.append(&PredefinedMenuItem::services(None))?;
    app.append(&PredefinedMenuItem::separator())?;
    app.append(&PredefinedMenuItem::hide(None))?;
    app.append(&PredefinedMenuItem::hide_others(None))?;
    app.append(&PredefinedMenuItem::show_all(None))?;
    app.append(&PredefinedMenuItem::separator())?;
    // Not the predefined Quit: that skips the shutdown that saves unsaved work.
    app.append(&MenuItem::with_id(
        QUIT_COMMAND,
        "Quit RustCode",
        true,
        "Cmd+Q".parse().ok(),
    ))?;
    menu.append(&app)?;

    for entry in model {
        let submenu = Submenu::new(&entry.title, true);
        append_muda_items(&submenu, &entry.items)?;
        menu.append(&submenu)?;
    }

    MenuEvent::set_event_handler(Some(move |event: MenuEvent| on_command(event.id.0)));
    menu.init_for_nsapp();
    Ok(menu)
}

/// Native Win32 `HMENU` bar attached when `window.titleBarStyle == "native"` on Windows.
#[cfg(all(windows, feature = "desktop"))]
pub mod windows_menu {
    use super::{NativeMenu, NativeMenuItem};
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateMenu, CreatePopupMenu, DestroyMenu, DrawMenuBar, SetMenu, HMENU,
        MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    };

    const FIRST_COMMAND_ID: u16 = 1000;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn format_item_label(item: &NativeMenuItem) -> String {
        let escaped = item.label.replace('&', "&&");
        match item.accelerator.as_deref() {
            Some(accel) if !accel.is_empty() => format!("{escaped}\t{accel}"),
            _ => escaped,
        }
    }

    /// Recursively populate a Win32 popup menu handle from [`NativeMenuItem`] entries.
    unsafe fn append_items(
        parent: HMENU,
        items: &[NativeMenuItem],
        next_id: &mut u16,
        command_map: &mut HashMap<u16, String>,
    ) {
        for item in items {
            if item.is_separator {
                let _ = AppendMenuW(parent, MF_SEPARATOR, 0, std::ptr::null());
            } else if !item.submenu.is_empty() {
                let sub = CreatePopupMenu();
                if sub.is_null() {
                    continue;
                }
                append_items(sub, &item.submenu, next_id, command_map);
                let label = to_wide_null(&item.label.replace('&', "&&"));
                let mut flags = MF_POPUP;
                if !item.enabled {
                    flags |= MF_GRAYED | MF_DISABLED;
                }
                if AppendMenuW(parent, flags, sub as usize, label.as_ptr()) == 0 {
                    let _ = DestroyMenu(sub);
                }
            } else {
                let id = *next_id;
                *next_id = next_id.saturating_add(1);
                if !item.command_id.is_empty() {
                    command_map.insert(id, item.command_id.clone());
                }
                let label = to_wide_null(&format_item_label(item));
                let mut flags = MF_STRING;
                if item.checked == Some(true) {
                    flags |= MF_CHECKED;
                }
                if !item.enabled {
                    flags |= MF_GRAYED | MF_DISABLED;
                }
                let _ = AppendMenuW(parent, flags, usize::from(id), label.as_ptr());
            }
        }
    }

    /// Owned Win32 `HMENU` bar plus its numeric `WM_COMMAND` -> command ID table.
    pub struct Win32NativeMenu {
        hmenu: HMENU,
        commands: HashMap<u16, String>,
    }

    impl Win32NativeMenu {
        /// Build a Win32 `HMENU` bar from `model`, attach it to `hwnd`, and return the owned
        /// menu plus its command map.
        ///
        /// # Safety
        /// `hwnd` must be a valid top-level Win32 window handle on the calling UI thread.
        pub unsafe fn attach(hwnd: HWND, model: &[NativeMenu]) -> Option<Self> {
            let bar = CreateMenu();
            if bar.is_null() {
                return None;
            }
            let mut next_id = FIRST_COMMAND_ID;
            let mut commands = HashMap::new();
            for top in model {
                let popup = CreatePopupMenu();
                if popup.is_null() {
                    continue;
                }
                append_items(popup, &top.items, &mut next_id, &mut commands);
                let title = to_wide_null(&top.title.replace('&', "&&"));
                if AppendMenuW(bar, MF_POPUP, popup as usize, title.as_ptr()) == 0 {
                    let _ = DestroyMenu(popup);
                }
            }
            if SetMenu(hwnd, bar) == 0 {
                let _ = DestroyMenu(bar);
                return None;
            }
            let _ = DrawMenuBar(hwnd);
            Some(Self {
                hmenu: bar,
                commands,
            })
        }

        pub fn commands(&self) -> &HashMap<u16, String> {
            &self.commands
        }

        /// Detach this menu from `hwnd` (without destroying the window) and free its Win32 handle.
        ///
        /// # Safety
        /// `hwnd` must be a valid Win32 window handle (or null if the window is already gone).
        pub unsafe fn detach_and_destroy(mut self, hwnd: HWND) {
            if !hwnd.is_null() {
                let _ = SetMenu(hwnd, std::ptr::null_mut());
                let _ = DrawMenuBar(hwnd);
            }
            if !self.hmenu.is_null() {
                let _ = DestroyMenu(self.hmenu);
                self.hmenu = std::ptr::null_mut();
            }
        }

        /// Disarm `Drop` when Windows has already destroyed the owning `HWND` (firing
        /// `WM_NCDESTROY`, which destroys any attached `HMENU`), avoiding Win32 calls on dead
        /// or potentially reused handles.
        pub fn forget_destroyed_by_os(mut self) {
            self.hmenu = std::ptr::null_mut();
        }
    }

    impl Drop for Win32NativeMenu {
        fn drop(&mut self) {
            if !self.hmenu.is_null() {
                // SAFETY: `self.hmenu` was created by `CreateMenu` and has not yet been destroyed.
                unsafe {
                    let _ = DestroyMenu(self.hmenu);
                }
                self.hmenu = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_workbench::titlebar::MenuBarDynamicState;

    #[test]
    fn test_menu_model_gives_accelerators_to_global_bindings_only() {
        let keybindings = KeybindingService::new();
        keybindings
            .replace_from_json(
                r#"[
                    {"key": "cmd+n", "command": "workbench.action.files.newUntitledFile", "when": "!isIOS"},
                    {"key": "cmd+s", "command": "workbench.action.files.save", "when": "editorTextFocus"},
                    {"key": "cmd+k z", "command": "workbench.action.toggleZenMode"}
                ]"#,
            )
            .unwrap();
        let model = menu_model(&TitleBarView::default_menus(), &keybindings);
        fn find_item<'a>(items: &'a [NativeMenuItem], command: &str) -> Option<&'a NativeMenuItem> {
            for item in items {
                if !item.is_separator && item.command_id == command {
                    return Some(item);
                }
                if let Some(found) = find_item(&item.submenu, command) {
                    return Some(found);
                }
            }
            None
        }
        let find = |command: &str| {
            model
                .iter()
                .find_map(|menu| find_item(&menu.items, command))
                .unwrap()
        };
        assert_eq!(model[0].title, "File");
        assert_eq!(
            find("workbench.action.files.newUntitledFile")
                .accelerator
                .as_deref(),
            Some("Cmd+N")
        );
        assert_eq!(find("workbench.action.files.save").accelerator, None);
        assert_eq!(find("workbench.action.toggleZenMode").accelerator, None);
    }

    #[test]
    fn test_menu_model_preserves_separators_submenus_checked_enabled_and_fingerprint() {
        let keybindings = KeybindingService::new();
        let mut tb = TitleBarView::new();
        tb.sync_dynamic_state(&MenuBarDynamicState {
            auto_save: true,
            zen_mode: true,
            word_wrap: true,
            has_active_editor: false,
            ..Default::default()
        });
        tb.set_recent_workspaces(&[std::path::PathBuf::from("/alpha"), std::path::PathBuf::from("/beta")]);

        let model = menu_model(&tb.menus, &keybindings);
        let file_menu = &model[0];
        assert!(
            file_menu.items.iter().any(|item| item.is_separator),
            "separators must be preserved in NativeMenu"
        );
        let recent = file_menu
            .items
            .iter()
            .find(|item| item.label == "Open Recent")
            .expect("Open Recent submenu must be present");
        assert!(!recent.submenu.is_empty());
        assert!(recent.submenu.iter().any(|e| e.label.contains("alpha")));
        let auto_save = file_menu
            .items
            .iter()
            .find(|item| item.command_id == "file.autoSave")
            .expect("Auto Save item must be present");
        assert_eq!(auto_save.checked, Some(true));
        let save = file_menu
            .items
            .iter()
            .find(|item| item.command_id == "workbench.action.files.save")
            .expect("Save item must be present");
        assert!(!save.enabled, "Save must be disabled when has_active_editor is false");

        let mut tracker = NativeMenuSyncTracker::new();
        assert!(tracker.should_apply(true, &model));
        assert!(
            !tracker.should_apply(true, &model),
            "unchanged menu model must not trigger rebuild"
        );

        // Changing a checkmark changes the fingerprint and triggers a single rebuild.
        tb.set_command_checked("file.autoSave", false);
        let updated = menu_model(&tb.menus, &keybindings);
        assert!(tracker.should_apply(true, &updated));
        assert!(!tracker.should_apply(true, &updated));

        // Deactivating (e.g. switching to custom titlebar) signals detach once, then idles.
        assert!(tracker.should_apply(false, &updated));
        assert!(!tracker.should_apply(false, &updated));
    }
}
