//! Tier 3 — Phase 11 M3: `accesskit` tree parity with the workbench accessibility tree,
//! IME composition through the window, High Contrast themes, and localization packs.

use accesskit::{Action, ActionRequest, Node, NodeId, TreeId};
use phase11_e2e::{headless_window, repo_root, TempWorkspace};
use rustcode_ext_host::manifest::ExtensionLoader;
use rustcode_platform::accessibility::{
    map_role_to_accesskit, AccessKitBridge, AccessibilityAction, AccessibleNode, AccessibleRole,
};
use rustcode_platform::render::{EventResult, InputEvent, Rect};
use rustcode_platform::theme::ThemeKind;
use rustcode_platform::Localizer;
use std::collections::{HashMap, HashSet};

fn bounds() -> Rect {
    Rect::from_xywh(0.0, 0.0, 1280.0, 800.0)
}

fn collect<'a>(node: &'a AccessibleNode, out: &mut Vec<&'a AccessibleNode>) {
    out.push(node);
    for child in &node.children {
        collect(child, out);
    }
}

#[test]
fn accesskit_tree_matches_workbench_accessibility_tree() {
    let (_ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::new("p11_a11y");
    let file = ws.write_file("src/main.rs", "fn main() {\n    println!(\"a11y\");\n}\n");
    window.open_workspace(ws.path());
    assert!(window.open_path(&file, false));

    let tree = window.accessibility_tree(bounds());
    let mut nodes = Vec::new();
    collect(&tree.root, &mut nodes);
    let ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), nodes.len(), "accessibility node ids must be unique");

    let mut bridge = AccessKitBridge::new();
    let update = bridge.build_full_update(&tree);
    let by_id: HashMap<NodeId, &Node> = update.nodes.iter().map(|(id, n)| (*id, n)).collect();
    assert_eq!(update.tree.as_ref().map(|t| t.root), bridge.node_id_for(&tree.root.id));

    for node in &nodes {
        let ak_id = bridge.node_id_for(&node.id).expect("every node has an accesskit id");
        let ak = by_id.get(&ak_id).expect("every node is in the full update");
        assert_eq!(ak.role(), map_role_to_accesskit(node.role), "role of {}", node.id);
        if !node.name.is_empty() {
            assert_eq!(ak.label(), Some(node.name.as_str()), "label of {}", node.id);
        }
        let expected_children: Vec<NodeId> = node
            .children
            .iter()
            .map(|c| bridge.node_id_for(&c.id).unwrap())
            .collect();
        // Editors prepend generated text-run children before their semantic children.
        assert!(
            ak.children().ends_with(&expected_children),
            "children of {} diverge",
            node.id
        );
    }

    // The focused editor exposes its text through runs + a text selection.
    let editor = nodes
        .iter()
        .find(|n| n.role == AccessibleRole::TextEditor)
        .expect("editor node");
    assert!(editor.value.as_deref().unwrap_or_default().contains("println!"));
    let editor_ak = by_id[&bridge.node_id_for(&editor.id).unwrap()];
    assert!(editor_ak.text_selection().is_some());
    assert!(editor_ak.children().len() > editor.children.len());

    // Unchanged tree -> no update; a focus change -> small incremental update.
    assert!(bridge.build_update(&window.accessibility_tree(bounds())).is_none());
    let search_id = "activityBar.workbench.view.search";
    let target = bridge.node_id_for(search_id).expect("activity bar search item");
    let request = ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: target,
        data: None,
    };
    let action = bridge.map_action_request(&request).expect("mapped action");
    assert_eq!(
        action,
        AccessibilityAction::Click {
            target_id: search_id.to_string()
        }
    );
    assert!(window.dispatch_accessibility_action(action));
    let delta = bridge
        .build_update(&window.accessibility_tree(bounds()))
        .expect("incremental update after activating Search");
    assert!(delta.tree.is_none(), "incremental updates must not resend tree info");
    assert!(delta.nodes.len() < update.nodes.len());
}

#[test]
fn ime_composition_commits_once_as_single_undo_step() {
    let (_ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::new("p11_ime");
    let file = ws.write_file("notes.txt", "ab");
    assert!(window.open_path(&file, false));
    let b = bounds();
    window.dispatch_event(&InputEvent::ImeEnabled, b);
    assert!(window.view.is_editable_focused());
    window.dispatch_event(
        &InputEvent::ImePreedit {
            text: "日本".to_string(),
            cursor: Some((0, "日本".len())),
        },
        b,
    );
    let editor = window.view.editor_area.active_editor().unwrap();
    assert_eq!(editor.text(), "ab", "preedit must not touch the buffer");
    assert!(editor.ime_composition.is_some());
    assert_eq!(
        window.dispatch_event(&InputEvent::ImeCommit("日本語".to_string()), b),
        EventResult::Consumed
    );
    let editor = window.view.editor_area.active_editor_mut().unwrap();
    assert!(editor.text().starts_with("日本語") || editor.text().ends_with("日本語"));
    assert_eq!(editor.text().matches("日本語").count(), 1);
    assert!(editor.undo());
    assert_eq!(editor.text(), "ab");
    window.dispatch_event(&InputEvent::ImeDisabled, b);
}

#[test]
fn high_contrast_themes_toggle_and_expose_contrast_borders() {
    let (ctx, mut window, _rt) = headless_window();
    let before = window.theme.current().kind;
    ctx.commands
        .execute("workbench.action.toggleHighContrast", None)
        .unwrap();
    window.drain_pending_command_effects();
    let hc = window.theme.current().clone();
    assert!(hc.kind.is_high_contrast(), "expected HC theme, got {:?}", hc.kind);
    assert!(hc.colors.contains_key("contrastBorder"));
    assert!(hc.colors.contains_key("contrastActiveBorder"));
    ctx.commands
        .execute("workbench.action.toggleHighContrast", None)
        .unwrap();
    window.drain_pending_command_effects();
    assert_eq!(window.theme.current().kind, before);
    assert!(matches!(before, ThemeKind::Dark | ThemeKind::Light));
}

#[test]
fn german_language_pack_localizes_core_ui_and_extension_nls() {
    let pack_dir = repo_root().join("resources").join("language-packs").join("de");
    let mut loader = ExtensionLoader::new();
    let ext = loader.load_from_dir(&pack_dir).expect("load de language pack");
    let packs = ext.localization_packs();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].language_id, "de");

    let localizer = Localizer::new("de");
    localizer.register_language_pack(packs[0].clone());
    localizer
        .load_bundle_file("de", packs[0].vscode_translation_path.as_ref().unwrap())
        .unwrap();
    assert_eq!(localizer.t("activityBar.search", "Search"), "Suchen");
    assert_eq!(
        localizer.localize("statusBar.problemsSummary", "{0} errors, {1} warnings", &["2", "1"]),
        "2 Fehler, 1 Warnungen"
    );
    // Unknown keys fall back to the English default.
    assert_eq!(localizer.t("does.not.exist", "Fallback"), "Fallback");

    // Extension manifest `%key%` placeholders resolve from package.nls.<locale>.json.
    let ws = TempWorkspace::new("p11_nls");
    ws.write_file(
        "package.json",
        r#"{"name":"nls-ext","publisher":"e2e","version":"1.0.0","engines":{"vscode":"^1.80.0"},
            "displayName":"%ext.displayName%",
            "contributes":{"commands":[{"command":"nls.hello","title":"%cmd.hello%"}]}}"#,
    );
    ws.write_file(
        "package.nls.json",
        r#"{"ext.displayName":"Hello Extension","cmd.hello":"Say Hello"}"#,
    );
    ws.write_file(
        "package.nls.de.json",
        r#"{"cmd.hello":{"message":"Hallo sagen","comment":["imperative"]}}"#,
    );
    let mut loader = ExtensionLoader::new();
    let ext = loader
        .load_from_dir_for_locale(ws.path(), "de")
        .expect("load localized extension");
    assert_eq!(ext.manifest.display_name.as_deref(), Some("Hello Extension"));
    let title = &ext.manifest.contributes.as_ref().unwrap().commands.as_ref().unwrap()[0].title;
    assert_eq!(title, "Hallo sagen");
}
