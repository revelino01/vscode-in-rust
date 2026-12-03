//! The macOS application menu: a model built from the title bar menus and the active
//! keymap, shown with `muda`.

use rustcode_platform::keybindings::KeybindingService;
use rustcode_workbench::titlebar::TopLevelMenu;

/// Menu item that saves state and ends the application.
pub const QUIT_COMMAND: &str = "workbench.action.quit";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuItem {
    pub command_id: String,
    pub label: String,
    pub accelerator: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

pub fn menu_model(menus: &[TopLevelMenu], keybindings: &KeybindingService) -> Vec<NativeMenu> {
    menus
        .iter()
        .map(|menu| NativeMenu {
            title: menu.label.clone(),
            items: menu
                .items
                .iter()
                .map(|item| NativeMenuItem {
                    command_id: item.command_id.clone(),
                    label: item.label.clone(),
                    accelerator: accelerator(&item.command_id, keybindings),
                })
                .collect(),
        })
        .collect()
}

/// Install `model` as the application menu. `on_command` receives the chosen command id.
/// Must run on the main thread once the application is up; keep the returned menu alive.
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
        for item in &entry.items {
            submenu.append(&MenuItem::with_id(
                item.command_id.as_str(),
                &item.label,
                true,
                item.accelerator.as_deref().and_then(|a| a.parse().ok()),
            ))?;
        }
        menu.append(&submenu)?;
    }

    MenuEvent::set_event_handler(Some(move |event: MenuEvent| on_command(event.id.0)));
    menu.init_for_nsapp();
    Ok(menu)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_workbench::titlebar::TitleBarView;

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
        let find = |command: &str| {
            model
                .iter()
                .flat_map(|menu| &menu.items)
                .find(|item| item.command_id == command)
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
}
