//! Editor domain E2E tests: Find & Replace, QuickInput (`:line[:col]`, `@symbol`),
//! multi-language syntax grammars, encodings, ripgrep search/replace, nucleo fuzzy ranking,
//! TextMate grammars, Tree-sitter incremental highlighting (desktop), snippets, language
//! configuration, sticky scroll, rainbow brackets, and 100 MB large-file virtualization.

use encoding_rs::{SHIFT_JIS, WINDOWS_1252};
use rustcode_app::multi_window::{OpenRequest, SingleInstanceBind, SingleInstanceIpc};
use rustcode_app::runtime::load_extension_themes;
use rustcode_base::context_key::ContextKeyExpr;
use rustcode_base::map_ext_to_lang_id;
use rustcode_editor::{
    expand_snippet_with_context, EditorAction, EditorView, GrammarRegistry, LanguageConfiguration,
    LanguageConfigurationRegistry, PieceTable, Position, Selection, SnippetContext,
    SnippetRegistry, SnippetSession, SyntaxHighlighter, SyntaxScope, TextDocument, TextEncoding,
    TextMateGrammar, WordWrapMode, LARGE_FILE_BYTE_THRESHOLD, LARGE_FILE_LINE_THRESHOLD,
};
use rustcode_e2e::{
    create_bridge_with_root, create_test_window, key_down, render_window_scene, repo_root,
    write_unpacked_extension, E2eWindow, TempWorkspace,
};
use rustcode_ext_host::ExtensionLoader;
use rustcode_platform::accessibility::AccessibleRole;
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::fs::{file_uri_to_path, path_to_file_uri, paths_equivalent, FileSystemService};
use rustcode_platform::keybindings::{KeyCombo, KeybindingService, Modifiers};
use rustcode_platform::os_ux::{ClipboardBackend, InMemoryClipboardBackend};
use rustcode_platform::render::{
    FontMetrics, InputEvent, KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent,
    MouseMoveEvent, Point, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ThemeService;
use rustcode_workbench::quickinput::{
    CommandPalette, CommandPaletteView, PaletteItem, PaletteItemKind, QuickInputMode,
};
use rustcode_workbench::search::{
    replace_in_workspace, search_document_symbols, search_files, search_text,
    search_workspace_symbols, try_search_text, SearchQuery,
};
use rustcode_workbench::workbench_view::FocusedRegion;
use rustcode_workbench::workspace::WorkspaceFolder;
use rustcode_workbench::WorkbenchWindow;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "desktop")]
use rustcode_editor::TreeSitterEngine;

// ============================================================================
// In-Editor Find & Replace (Ctrl+F / Ctrl+H)
// ============================================================================

#[test]
fn find_ctrl_f_opens_widget_and_highlights_matches() {
    let ws = TempWorkspace::new();
    ws.write_file("src/main.rs", "let foo = 1;\nlet bar = foo + foo;\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("src/main.rs");
    let base_quads = win.render().quads().len();

    let consumed = win.dispatch_ctrl_char('f').is_consumed();
    assert!(consumed, "Ctrl+F must be consumed to open Find widget");

    win.type_text("foo");
    let scene = win.render();
    assert!(
        scene.contains_text("1 of 3"),
        "Find widget must render '1 of 3' for 3 matches, scene text: {}",
        scene.all_text()
    );
    assert!(
        scene.quads().len() > base_quads,
        "Find widget & match highlights must add quads to Scene"
    );

    let tree = win.accessibility_tree();
    let has_find_a11y = tree.to_flat_list().iter().any(|n| {
        let id_l = n.id.to_ascii_lowercase();
        let name_l = n.name.to_ascii_lowercase();
        (id_l.contains("find") || name_l.contains("find"))
            && matches!(
                n.role,
                AccessibleRole::Dialog | AccessibleRole::TextInput | AccessibleRole::Panel
            )
    });
    assert!(
        has_find_a11y,
        "AccessibilityTree must expose Find widget nodes"
    );
}

#[test]
fn find_enter_f3_and_shift_navigation() {
    let ws = TempWorkspace::new();
    ws.write_file("lines.txt", "alpha one\nalpha two\nalpha three\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("lines.txt");
    assert!(win.dispatch_ctrl_char('f').is_consumed());
    win.type_text("alpha");

    let s1 = win.render();
    assert!(s1.contains_text("1 of 3"), "got: {}", s1.all_text());

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    let s2 = win.render();
    assert!(s2.contains_text("2 of 3"), "got: {}", s2.all_text());
    assert_eq!(win.active_editor().unwrap().primary_position().line, 1);

    win.dispatch_key(KeyCode::F3, Modifiers::none(), None);
    let s3 = win.render();
    assert!(s3.contains_text("3 of 3"), "got: {}", s3.all_text());
    assert_eq!(win.active_editor().unwrap().primary_position().line, 2);

    assert!(win.dispatch_shift_key(KeyCode::F3));
    let s2_back = win.render();
    assert!(s2_back.contains_text("2 of 3"), "got: {}", s2_back.all_text());
    assert_eq!(win.active_editor().unwrap().primary_position().line, 1);

    win.dispatch_shift_key(KeyCode::Enter);
    let s1_back = win.render();
    assert!(s1_back.contains_text("1 of 3"), "got: {}", s1_back.all_text());
    assert_eq!(win.active_editor().unwrap().primary_position().line, 0);
}

#[test]
fn find_case_whole_word_and_regex_toggles() {
    let ws = TempWorkspace::new();
    ws.write_file("tokens.txt", "Foo foo foobar f123 f99\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("tokens.txt");
    assert!(win.dispatch_ctrl_char('f').is_consumed());
    win.type_text("foo");

    let s_default = win.render();
    assert!(s_default.contains_text("1 of 3"), "got: {}", s_default.all_text());

    assert!(win.click_a11y_node("Match Case") || win.click_scene_text("Aa"));
    let s_case = win.render();
    assert!(s_case.contains_text("1 of 2"), "got: {}", s_case.all_text());

    assert!(win.click_a11y_node("Whole Word") || win.click_scene_text("ab"));
    let s_word = win.render();
    assert!(s_word.contains_text("1 of 1"), "got: {}", s_word.all_text());

    // Disable Aa & ab, enable Regex .* and search f[0-9]+
    assert!(win.click_a11y_node("Match Case") || win.click_scene_text("Aa"));
    assert!(win.click_a11y_node("Whole Word") || win.click_scene_text("ab"));
    assert!(win.click_a11y_node("Use Regular Expression") || win.click_scene_text(".*"));

    for _ in 0..3 {
        win.dispatch_key(KeyCode::Backspace, Modifiers::none(), None);
    }
    win.type_text("f[0-9]+");
    let s_regex = win.render();
    assert!(s_regex.contains_text("1 of 2"), "got: {}", s_regex.all_text());
}

#[test]
fn find_ctrl_h_replace_single_and_replace_all() {
    let ws = TempWorkspace::new();
    ws.write_file("pets.txt", "one cat\ntwo cat\nthree cat\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("pets.txt");
    assert!(win.dispatch_ctrl_char('h').is_consumed());

    win.type_text("cat");
    win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
    win.type_text("dog");

    assert!(win.click_a11y_node("Replace") || win.click_scene_text("Replace"));
    let mid = win.active_editor_text().unwrap();
    assert_eq!(mid.matches("dog").count(), 1);
    assert_eq!(mid.matches("cat").count(), 2);

    assert!(
        win.click_a11y_node("Replace All")
            || win.click_scene_text("Replace All")
            || win.click_scene_text("All")
    );
    assert_eq!(
        win.active_editor_text().unwrap(),
        "one dog\ntwo dog\nthree dog\n"
    );
}

#[test]
fn find_atomic_undo_replace_all_and_escape_dismiss() {
    let ws = TempWorkspace::new();
    let original = "let v = old + old + old;\n";
    ws.write_file("undo.rs", original);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("undo.rs");
    assert!(win.dispatch_ctrl_char('h').is_consumed());
    win.type_text("old");
    win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
    win.type_text("new");

    assert!(
        win.click_a11y_node("Replace All")
            || win.click_scene_text("Replace All")
            || win.click_scene_text("All")
    );
    assert_eq!(
        win.active_editor_text().unwrap(),
        "let v = new + new + new;\n"
    );

    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    let after_esc = win.render();
    assert!(!after_esc.contains_text("Replace All") && !after_esc.contains_text("No results"));

    win.dispatch_ctrl_char('z');
    assert_eq!(win.active_editor_text().unwrap(), original);
}

#[test]
fn find_escape_restores_editor_focus_and_refind_updates() {
    let ws = TempWorkspace::new();
    ws.write_file("edit.txt", "target line\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("edit.txt");
    assert!(win.dispatch_ctrl_char('f').is_consumed());
    win.type_text("target");
    assert!(win.render().contains_text("1 of 1"));

    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    win.type_text("X");
    let text = win.active_editor_text().unwrap();
    assert!(text.contains('X'), "got: {text:?}");
}

#[test]
fn find_empty_query_shows_no_results() {
    let ws = TempWorkspace::new();
    ws.write_file("sample.rs", "fn hello() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("sample.rs");
    assert!(win.dispatch_ctrl_char('f').is_consumed());

    let s_empty = win.render();
    assert!(s_empty.contains_text("No results"), "got: {}", s_empty.all_text());
    assert!(!s_empty.contains_text("1 of "));

    win.type_text("h");
    assert!(win.render().contains_text("1 of 1"));
    win.dispatch_key(KeyCode::Backspace, Modifiers::none(), None);
    let s_cleared = win.render();
    assert!(
        s_cleared.contains_text("No results"),
        "got: {}",
        s_cleared.all_text()
    );
}

#[test]
fn find_zero_width_regex_does_not_hang() {
    let ws = TempWorkspace::new();
    ws.write_file("zw.txt", "abc\ndef\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("zw.txt");
    assert!(win.dispatch_ctrl_char('f').is_consumed());

    assert!(win.click_a11y_node("Use Regular Expression") || win.click_scene_text(".*"));

    for pat in ["^", ".*", "a*"] {
        for _ in 0..8 {
            win.dispatch_key(KeyCode::Backspace, Modifiers::none(), None);
        }
        win.type_text(pat);
        let scene = win.render();
        assert!(
            scene.contains_text(" of ") || scene.contains_text("No results"),
            "Zero-width regex '{pat}' must render bounded match status"
        );
        win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    }
}

#[test]
fn find_invalid_regex_shows_error_without_panic() {
    let ws = TempWorkspace::new();
    let content = "hello [world]\n";
    ws.write_file("bad_regex.txt", content);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("bad_regex.txt");
    assert!(win.dispatch_ctrl_char('h').is_consumed());

    assert!(win.click_a11y_node("Use Regular Expression") || win.click_scene_text(".*"));

    win.type_text("[unclosed");
    let scene = win.render();
    assert!(
        scene.contains_text("No results")
            || scene.all_text().to_ascii_lowercase().contains("invalid")
            || scene.all_text().to_ascii_lowercase().contains("error"),
        "got: {}",
        scene.all_text()
    );

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    let _ = win.click_a11y_node("Replace All") || win.click_scene_text("All");
    assert_eq!(win.active_editor_text().as_deref(), Some(content));
}

#[test]
fn find_utf16_surrogate_pairs_and_crlf_positions() {
    let ws = TempWorkspace::new();
    let crlf_text = "🚀 café\r\nhello 🚀 world\r\n";
    ws.write_file("utf16.txt", crlf_text);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("utf16.txt");
    assert!(win.dispatch_ctrl_char('h').is_consumed());

    win.type_text("café");
    let scene = win.render();
    assert!(scene.contains_text("1 of 1"), "got: {}", scene.all_text());

    let pos = win.active_editor().unwrap().primary_position();
    assert_eq!(pos.line, 0);
    assert!(pos.column == 3 || pos.column == 7, "got {pos:?}");

    win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
    win.type_text("tea");
    assert!(
        win.click_a11y_node("Replace All")
            || win.click_scene_text("Replace All")
            || win.click_scene_text("All")
    );
    assert_eq!(
        win.active_editor_text().as_deref(),
        Some("🚀 tea\r\nhello 🚀 world\r\n")
    );
}

#[test]
fn find_selection_seeded_and_wrap_around() {
    let ws = TempWorkspace::new();
    ws.write_file("wrap.txt", "word one\nword two\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("wrap.txt");
    {
        let ed = win.window.view.editor_area.active_editor_mut().unwrap();
        *ed.cursor_state.primary_mut() =
            Selection::new(Position::new(0, 0), Position::new(0, 4));
    }

    assert!(win.dispatch_ctrl_char('f').is_consumed());
    let s1 = win.render();
    assert!(s1.contains_text("1 of 2"), "got: {}", s1.all_text());

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(win.render().contains_text("2 of 2"));
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(win.render().contains_text("1 of 2"));

    win.dispatch_shift_key(KeyCode::Enter);
    assert!(win.render().contains_text("2 of 2"));
}

#[test]
fn find_unfolding_collapsed_fold_containing_match() {
    let ws = TempWorkspace::new();
    ws.write_file("fold.rs", "fn outer() {\n    let hidden_secret = 42;\n}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("fold.rs");
    {
        let ed = win.window.view.editor_area.active_editor_mut().unwrap();
        ed.set_primary_position(Position::new(0, 0));
        assert!(ed.fold_at_cursor());
        assert!(ed.folding_model.is_collapsed(0));
    }

    assert!(win.dispatch_ctrl_char('f').is_consumed());
    win.type_text("hidden_secret");
    let _ = win.render();
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    let ed = win.active_editor().unwrap();
    assert!(!ed.folding_model.is_collapsed(0));
    assert_eq!(ed.primary_position().line, 1);
}

// ============================================================================
// QuickInput `:line[:col]` (Ctrl+G) & `@symbol` (Ctrl+Shift+O)
// ============================================================================

#[test]
fn quickinput_ctrl_g_opens_colon_mode_and_jumps_line_col() {
    let ws = TempWorkspace::new();
    ws.write_file("nav.rs", "line1\nline2\nline3_abcdef\nline4\nline5\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("nav.rs");

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    let pal_scene = win.render();
    assert!(
        pal_scene.contains_text(":")
            || win
                .accessibility_tree()
                .find_by_id("workbench.commandPalette")
                .is_some()
    );

    win.type_text("3:5");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(2, 4)
    );
    assert!(!win.window.view.is_command_palette_open);
}

#[test]
fn quickinput_colon_line_without_col_jumps_to_col_zero() {
    let ws = TempWorkspace::new();
    ws.write_file("nav2.rs", "alpha\nbeta\ngamma\ndelta\nepsilon\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("nav2.rs");
    win.window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(Position::new(0, 3));

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    win.type_text("4");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(3, 0)
    );
}

#[test]
fn quickinput_ctrl_shift_o_populates_document_symbols_and_jumps() {
    let ws = TempWorkspace::new();
    ws.write_file(
        "src/lib.rs",
        "fn first_fn() {}\n\nstruct MyStruct {\n    val: i32,\n}\n\nfn target_fn() {}\n",
    );

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("src/lib.rs");

    assert!(win.dispatch_ctrl_shift_char('o'));
    let scene = win.render();
    assert!(
        scene.contains_text("first_fn") && scene.contains_text("target_fn"),
        "got: {}",
        scene.all_text()
    );

    win.type_text("target_fn");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(win.active_editor().unwrap().primary_position().line, 6);
}

#[test]
fn quickinput_ctrl_p_prefix_switch_to_symbol_and_line_modes() {
    let ws = TempWorkspace::new();
    ws.write_file(
        "app.py",
        "def alpha():\n    pass\n\ndef beta_helper():\n    return 1\n",
    );

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("app.py");

    assert!(win.dispatch_ctrl_char('p').is_consumed());
    win.type_text("@beta_helper");
    let _sym_scene = win.render();
    let sym_tree = win.accessibility_tree();
    let sym_results = sym_tree
        .find_by_id("commandPalette.results")
        .expect("CommandPalette results must be exposed in AccessibilityTree");
    assert!(sym_results
        .children
        .iter()
        .any(|c| c.name.contains("beta_helper")));
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(win.active_editor().unwrap().primary_position().line, 3);

    assert!(win.dispatch_ctrl_char('p').is_consumed());
    win.type_text(":2:5");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(1, 4)
    );
}

#[test]
fn quickinput_palette_open_file_preserves_line_and_col() {
    let ws = TempWorkspace::new();
    ws.write_file("a.rs", "fn a() {}\n");
    let b_path = ws.write_file("b.rs", "// one\n// two\nfn target_in_b() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("a.rs");

    let mut palette = CommandPalette::new();
    palette.set_items(vec![PaletteItem {
        command_id: "open:b".to_string(),
        label: "b.rs".to_string(),
        category: Some("Go to Line".to_string()),
        keybinding: None,
        path: Some(b_path),
        line: Some(3),
        column: Some(4),
        item_kind: PaletteItemKind::File,
    }]);
    palette.open_mode(QuickInputMode::File);
    win.window
        .view
        .open_command_palette(CommandPaletteView::new(palette));

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    let pos = win.active_editor().unwrap().primary_position();
    assert_eq!(pos.line, 2, "got {pos:?}");
    assert!(pos.column >= 3, "got {pos:?}");
}

#[test]
fn quickinput_colon_zero_clamps_to_line_one() {
    let ws = TempWorkspace::new();
    ws.write_file("clamp0.rs", "l1\nl2\nl3\nl4\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("clamp0.rs");
    win.window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(Position::new(2, 1));

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    win.type_text("0");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(0, 0)
    );
}

#[test]
fn quickinput_colon_overflow_clamps_to_last_line() {
    let ws = TempWorkspace::new();
    ws.write_file("clamp_end.rs", "a\nb\nc\nd");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("clamp_end.rs");

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    win.type_text("999999");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert_eq!(win.active_editor().unwrap().primary_position().line, 3);
}

#[test]
fn quickinput_colon_line_overflow_col_clamps_to_utf16_length() {
    let ws = TempWorkspace::new();
    // Line 1 ("🚀x") has UTF-8 byte len 5 and UTF-16 code-unit len 3.
    ws.write_file("utf16_col.txt", "line0\n🚀x\nline2\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("utf16_col.txt");

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    win.type_text("2:99999");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(1, 3)
    );
}

#[test]
fn quickinput_non_numeric_colon_shows_prompt_without_jumping() {
    let ws = TempWorkspace::new();
    ws.write_file("nonnum.rs", "line0\nline1\nline2\nline3\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("nonnum.rs");
    win.window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(Position::new(2, 1));

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    win.type_text("abc");
    let scene = win.render();
    assert!(
        scene.contains_text("line") || scene.contains_text("Line"),
        "got: {}",
        scene.all_text()
    );

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(2, 1)
    );
}

#[test]
fn quickinput_at_symbol_empty_unsupported_and_escape_cancels() {
    let ws = TempWorkspace::new();
    ws.write_file("empty.txt", "");
    ws.write_file("funcs.rs", "fn one() {}\nfn two() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("empty.txt");
    assert!(win.dispatch_ctrl_shift_char('o'));
    let _ = win.render();
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    assert!(!win.window.view.is_command_palette_open);

    win.open_file_from_disk("funcs.rs");
    win.window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(Position::new(0, 3));

    assert!(win.dispatch_ctrl_shift_char('o'));
    win.type_text("two");
    let _ = win.render();
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);

    assert!(!win.window.view.is_command_palette_open);
    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(0, 3)
    );
}

// ============================================================================
// Syntax Grammars & Language Tokenizers
// ============================================================================

#[test]
fn grammar_registry_resolves_seven_additional_languages_by_id_and_path() {
    let reg = GrammarRegistry::new();

    for (id, paths) in [
        ("go", vec!["main.go"]),
        ("c", vec!["lib.c", "include/header.h"]),
        ("cpp", vec!["engine.cpp", "mod.cc", "vec.cxx", "api.hpp"]),
        ("html", vec!["index.html", "about.htm"]),
        ("css", vec!["styles.css"]),
        ("scss", vec!["theme.scss"]),
        ("less", vec!["base.less"]),
        ("toml", vec!["Cargo.toml"]),
        ("yaml", vec!["ci.yaml", "config.yml"]),
    ] {
        let by_id = reg
            .get_by_id(id)
            .unwrap_or_else(|| panic!("GrammarRegistry must register '{id}'"));
        assert_eq!(by_id.language_id(), id);
        for p in paths {
            assert_eq!(
                reg.get_for_path(Path::new(p)).language_id(),
                id,
                "get_for_path({p}) must resolve '{id}'"
            );
        }
    }
}

#[test]
fn text_document_assigns_expected_language_id() {
    for (filename, expected_id) in [
        ("server.go", "go"),
        ("driver.c", "c"),
        ("driver.h", "c"),
        ("widget.cpp", "cpp"),
        ("widget.hpp", "cpp"),
        ("page.html", "html"),
        ("style.css", "css"),
        ("Cargo.toml", "toml"),
        ("deploy.yaml", "yaml"),
        ("deploy.yml", "yaml"),
    ] {
        let doc = TextDocument::new("", Some(PathBuf::from(filename)), None);
        assert_eq!(doc.language_id, expected_id);
    }
}

#[test]
fn grammar_go_c_cpp_emit_keyword_string_comment_number_scopes() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    for (lang, line) in [
        ("go", "const msg = \"hello\"; var n = 42 // go comment"),
        ("c", "int x = 100; const char *s = \"ok\"; // c comment"),
        ("cpp", "constexpr auto s = \"cpp\"; int n = 7; // cpp comment"),
    ] {
        let mut hl = SyntaxHighlighter::for_language(lang, theme.clone(), &reg);
        let spans = hl.get_line_tokens(0, line);
        assert!(spans.iter().any(|s| matches!(
            s.scope,
            SyntaxScope::Keyword
                | SyntaxScope::KeywordControl
                | SyntaxScope::StorageType
                | SyntaxScope::Type
        )));
        assert!(spans.iter().any(|s| matches!(
            s.scope,
            SyntaxScope::String | SyntaxScope::StringQuoted | SyntaxScope::StringTemplate
        )));
        assert!(spans
            .iter()
            .any(|s| matches!(s.scope, SyntaxScope::Number | SyntaxScope::ConstantNumeric)));
        assert!(spans.iter().any(|s| matches!(
            s.scope,
            SyntaxScope::Comment | SyntaxScope::CommentLine | SyntaxScope::CommentBlock
        )));
    }
}

#[test]
fn grammar_html_and_css_emit_tag_selector_property_scopes() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    let mut html_hl = SyntaxHighlighter::for_language("html", theme.clone(), &reg);
    let html_spans = html_hl.get_line_tokens(0, "<div class=\"hero\"><!-- note -->Hi</div>");
    assert!(html_spans.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::Keyword | SyntaxScope::Type | SyntaxScope::EntityNameType | SyntaxScope::Property
    )));
    assert!(html_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::String | SyntaxScope::StringQuoted)));
    assert!(html_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::Comment | SyntaxScope::CommentBlock)));

    let mut css_hl = SyntaxHighlighter::for_language("css", theme, &reg);
    let css_spans = css_hl.get_line_tokens(0, ".btn { color: #ff00aa; margin: 12px; } /* box */");
    assert!(css_spans.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::Property
            | SyntaxScope::Variable
            | SyntaxScope::Type
            | SyntaxScope::EntityNameType
            | SyntaxScope::Keyword
    )));
    assert!(css_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::Number | SyntaxScope::ConstantNumeric)));
    assert!(css_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::Comment | SyntaxScope::CommentBlock)));
}

#[test]
fn grammar_toml_and_yaml_emit_key_string_comment_scopes() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    let mut toml_hl = SyntaxHighlighter::for_language("toml", theme.clone(), &reg);
    let toml_spans = toml_hl.get_line_tokens(0, "name = \"rustcode\" # pkg");
    assert!(toml_spans.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::Property | SyntaxScope::Variable | SyntaxScope::Keyword
    )));
    assert!(toml_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::String | SyntaxScope::StringQuoted)));
    assert!(toml_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::Comment | SyntaxScope::CommentLine)));

    let mut yaml_hl = SyntaxHighlighter::for_language("yaml", theme, &reg);
    let yaml_spans = yaml_hl.get_line_tokens(0, "image: \"alpine:3.19\" # base");
    assert!(yaml_spans.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::Property | SyntaxScope::Variable | SyntaxScope::Keyword
    )));
    assert!(yaml_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::String | SyntaxScope::StringQuoted)));
    assert!(yaml_spans
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::Comment | SyntaxScope::CommentLine)));
}

#[test]
fn grammar_empty_and_whitespace_lines_yield_zero_tokens() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    for lang in ["go", "c", "cpp", "html", "css", "toml", "yaml"] {
        let grammar = reg
            .get_by_id(lang)
            .unwrap_or_else(|| panic!("Missing grammar '{lang}'"));
        let mut hl = SyntaxHighlighter::new(grammar, theme.clone());
        assert!(hl.get_line_tokens(0, "").is_empty());
        assert!(hl.get_line_tokens(1, "   \t  ").is_empty());
    }
}

#[test]
fn grammar_unclosed_multiline_constructs_propagate_state() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    for lang in ["go", "c", "cpp", "css"] {
        let g = reg
            .get_by_id(lang)
            .unwrap_or_else(|| panic!("Missing grammar '{lang}'"));
        let mut hl = SyntaxHighlighter::new(g, theme.clone());
        let _ = hl.get_line_tokens(0, "/* start multiline comment");
        let mid = hl.get_line_tokens(1, "still inside block comment");
        assert!(mid
            .iter()
            .any(|s| matches!(s.scope, SyntaxScope::Comment | SyntaxScope::CommentBlock)));
    }

    let mut html_hl = SyntaxHighlighter::new(reg.get_by_id("html").unwrap(), theme.clone());
    let _ = html_hl.get_line_tokens(0, "<!-- open comment");
    let html_mid = html_hl.get_line_tokens(1, "middle of html comment");
    assert!(html_mid
        .iter()
        .any(|s| matches!(s.scope, SyntaxScope::Comment | SyntaxScope::CommentBlock)));

    let mut go_hl = SyntaxHighlighter::new(reg.get_by_id("go").unwrap(), theme.clone());
    let _ = go_hl.get_line_tokens(0, "s := `raw line 1");
    let go_mid = go_hl.get_line_tokens(1, "raw line 2");
    assert!(go_mid.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::String | SyntaxScope::StringQuoted | SyntaxScope::StringTemplate
    )));

    let mut toml_hl = SyntaxHighlighter::new(reg.get_by_id("toml").unwrap(), theme.clone());
    let _ = toml_hl.get_line_tokens(0, "desc = \"\"\"first line");
    let toml_mid = toml_hl.get_line_tokens(1, "second line");
    assert!(toml_mid.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::String | SyntaxScope::StringQuoted | SyntaxScope::StringTemplate
    )));

    let mut cpp_hl = SyntaxHighlighter::new(reg.get_by_id("cpp").unwrap(), theme);
    let _ = cpp_hl.get_line_tokens(0, "const char* s = R\"(line1");
    let cpp_mid = cpp_hl.get_line_tokens(1, "line2");
    assert!(cpp_mid.iter().any(|s| matches!(
        s.scope,
        SyntaxScope::String | SyntaxScope::StringQuoted | SyntaxScope::StringTemplate
    )));
}

#[test]
fn grammar_multibyte_utf8_preserves_char_boundaries() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    let cases = [
        ("go", "msg := \"🚀 café 日本語\" // comment 🚀"),
        ("c", "const char* s = \"🚀 café\"; /* 🚀 */"),
        ("cpp", "std::string s = \"🚀 café\"; // 日本語"),
        ("html", "<p title=\"🚀 café\">Hello 🚀 日本語</p>"),
        ("css", "/* 🚀 café */ .btn { content: \"🚀\"; }"),
        ("toml", "title = \"🚀 café 日本語\" # 🚀"),
        ("yaml", "greeting: \"🚀 café 日本語\" # 🚀"),
    ];

    for (lang, line) in cases {
        let g = reg
            .get_by_id(lang)
            .unwrap_or_else(|| panic!("Missing grammar '{lang}'"));
        let mut hl = SyntaxHighlighter::new(g, theme.clone());
        let spans = hl.get_line_tokens(0, line);
        assert!(!spans.is_empty());
        for span in spans {
            assert!(
                span.start <= span.end
                    && span.end <= line.len()
                    && line.is_char_boundary(span.start)
                    && line.is_char_boundary(span.end)
            );
        }
    }
}

#[test]
fn grammar_crlf_line_endings_do_not_corrupt_tokens() {
    let reg = GrammarRegistry::new();
    let theme = ThemeService::default_dark_theme();

    let cases = [
        ("go", "return 42\r"),
        ("c", "return 0;\r"),
        ("cpp", "constexpr int x = 9;\r"),
        ("html", "<div>ok</div>\r"),
        ("css", "color: red;\r"),
        ("toml", "port = 8080\r"),
        ("yaml", "port: 8080\r"),
    ];

    for (lang, line) in cases {
        let g = reg
            .get_by_id(lang)
            .unwrap_or_else(|| panic!("Missing grammar '{lang}'"));
        let mut hl = SyntaxHighlighter::new(g, theme.clone());
        let spans = hl.get_line_tokens(0, line);
        assert!(spans.iter().any(|s| s.scope != SyntaxScope::Plain));
        for span in spans {
            assert!(
                span.end <= line.len()
                    && line.is_char_boundary(span.start)
                    && line.is_char_boundary(span.end)
            );
        }
    }
}

#[test]
fn grammar_unknown_extension_falls_back_to_plaintext() {
    let reg = GrammarRegistry::new();
    assert_eq!(
        reg.get_for_path(Path::new("archive.unknownext99"))
            .language_id(),
        "plaintext"
    );
    assert_eq!(
        reg.get_for_path(Path::new("Makefile_no_ext")).language_id(),
        "plaintext"
    );
    assert_eq!(
        TextDocument::new("hello", None, None).language_id,
        "plaintext"
    );
}

// ============================================================================
// Cross-Feature Editor Workflows & Polyglot Editing
// ============================================================================

#[tokio::test]
async fn find_replace_undo_save_and_doc_events() {
    let ws = TempWorkspace::new();
    let initial = "fn alpha() {\n    let legacy = 1;\n    let sum = legacy + legacy;\n}\n";
    ws.write_file("src/refactor.rs", initial);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    assert!(win.window.language_bridge.is_some());

    let uri = win.open_file_from_disk("src/refactor.rs");

    assert!(win.dispatch_ctrl_char('h').is_consumed());
    win.type_text("legacy");
    let scene_after_query = win.render();
    assert!(
        scene_after_query.contains_text("1 of 3") || scene_after_query.contains_text("3 of 3"),
        "got: {}",
        scene_after_query.all_text()
    );

    win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
    win.type_text("modern");

    assert!(
        win.click_a11y_node("Replace All")
            || win.click_scene_text("Replace All")
            || win.click_scene_text("All")
    );

    let replaced = win.active_editor_text().expect("active editor");
    assert!(!replaced.contains("legacy") && replaced.matches("modern").count() == 3);

    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    win.dispatch_ctrl_char('z');
    assert_eq!(win.active_editor_text().unwrap(), initial);

    win.dispatch_ctrl_char('y');
    let after_redo = win.active_editor_text().unwrap();
    assert_eq!(after_redo.matches("modern").count(), 3);

    win.dispatch_ctrl_char('s');
    let on_disk = ws.read_file("src/refactor.rs");
    assert_eq!(on_disk, after_redo, "Ctrl+S must save {uri}");
    assert!(!win.active_editor().unwrap().is_dirty());
}

#[test]
fn quickinput_goto_line_symbol_and_go_tokenizer() {
    let ws = TempWorkspace::new();
    let go_src = "package main\n\nfunc helperAlpha() int {\n\treturn 42\n}\n\nfunc main() {\n\t_ = helperAlpha()\n}\n";
    let go_path = ws.write_file("cmd/main.go", go_src);

    let registry = GrammarRegistry::new();
    let go_grammar = registry.get_by_id("go").expect("go grammar registered");
    assert_eq!(go_grammar.language_id(), "go");
    assert_eq!(registry.get_for_path(&go_path).language_id(), "go");

    let mut hl = SyntaxHighlighter::for_language(
        "go",
        ThemeService::new().current().clone(),
        &registry,
    );
    let spans = hl.get_line_tokens(2, "func helperAlpha() int {");
    assert!(spans.iter().any(|s| s.scope != SyntaxScope::Plain));

    let symbols = search_document_symbols(go_src, &go_path);
    assert!(symbols.iter().any(|s| s.name == "helperAlpha"));

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("cmd/main.go");

    assert!(win.dispatch_ctrl_shift_char('o'));
    win.type_text("helperAlpha");
    assert!(win.render().contains_text("helperAlpha"));
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(win.active_editor().unwrap().primary_position().line, 2);

    assert!(win.dispatch_ctrl_char('g').is_consumed());
    win.type_text("8:5");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(7, 4)
    );

    win.dispatch_ctrl_char('f');
    win.type_text("helperAlpha");
    let find_scene = win.render();
    assert!(find_scene.contains_text("1 of 2") || find_scene.contains_text("2 of 2"));
}

#[tokio::test]
async fn workspace_config_live_update_and_minimap() {
    let ws = TempWorkspace::new();
    ws.write_file("src/main.rs", "fn main() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("src/main.rs");
    let bridge = win.window.language_bridge.clone().expect("bridge wired");

    assert!(win.active_editor().unwrap().minimap_enabled);

    let changed_keys: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let changed_keys_clone = Arc::clone(&changed_keys);
    let _sub = win.window.config.on_did_change.event().attach(move |ev| {
        changed_keys_clone
            .lock()
            .unwrap()
            .extend(ev.affected_keys.iter().cloned());
    });

    let res = bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({
                "key": "editor.minimap.enabled",
                "value": false,
                "target": 1
            }),
        )
        .await;
    assert!(res.is_some());

    win.window.sync_configuration();
    assert!(!win.active_editor().unwrap().minimap_enabled);
    assert!(changed_keys
        .lock()
        .unwrap()
        .iter()
        .any(|k| k == "editor.minimap.enabled"));
}

#[tokio::test]
async fn env_clipboard_and_editor_find() {
    let ws = TempWorkspace::new();
    ws.write_file(
        "notes.txt",
        "first token_xyz_42 line\nsecond line\nthird token_xyz_42 line\n",
    );

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let bridge = win.window.language_bridge.clone().expect("bridge wired");
    win.open_file_from_disk("notes.txt");

    bridge
        .handle_rpc_message("env.clipboardWrite", &json!({ "value": "token_xyz_42" }))
        .await;
    let clip = bridge
        .handle_rpc_message("env.clipboardRead", &json!({}))
        .await
        .and_then(|v| v.as_str().map(ToString::to_string))
        .unwrap_or_default();
    assert_eq!(clip, "token_xyz_42");

    win.dispatch_ctrl_char('f');
    win.type_text(&clip);
    let scene = win.render();
    assert!(scene.contains_text("1 of 2") || scene.contains_text("2 of 2"));
}

#[test]
fn default_keymaps_and_fourteen_grammars_registered() {
    let root = repo_root();

    let keymap_str =
        std::fs::read_to_string(root.join("resources/default-keymaps/linux.json")).unwrap();
    let kb = KeybindingService::new();
    kb.load_keybindings_json(&keymap_str)
        .expect("linux.json must parse cleanly");
    assert_eq!(kb.lookup_keybinding("actions.find").as_deref(), Some("Ctrl+F"));
    assert_eq!(
        kb.lookup_keybinding("editor.action.startFindReplaceAction")
            .as_deref(),
        Some("Ctrl+H")
    );
    assert_eq!(
        kb.lookup_keybinding("workbench.action.gotoLine").as_deref(),
        Some("Ctrl+G")
    );
    assert_eq!(
        kb.lookup_keybinding("workbench.action.gotoSymbol")
            .as_deref(),
        Some("Ctrl+Shift+O")
    );

    let reg = GrammarRegistry::new();
    for id in [
        "rust",
        "javascript",
        "typescript",
        "python",
        "json",
        "markdown",
        "plaintext",
        "go",
        "c",
        "cpp",
        "html",
        "css",
        "toml",
        "yaml",
    ] {
        assert!(
            reg.get_by_id(id).is_some(),
            "GrammarRegistry::new() must register '{id}'"
        );
    }
}

#[test]
fn command_palette_goto_line_and_explorer_sync() {
    let ws = TempWorkspace::new();
    ws.write_file(
        "src/math_utils.rs",
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn mul(a: i32, b: i32) -> i32 {\n    a * b\n}\n",
    );

    let mut win = E2eWindow::with_temp_workspace(&ws);
    assert!(win.click_a11y_node("src") || win.click_scene_text("src"));
    win.open_file_from_disk("src/math_utils.rs");

    let sidebar_before = win.window.view.layout.sidebar_visible;
    win.dispatch_ctrl_shift_char('p');
    win.type_text("toggleSidebar");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_ne!(win.window.view.layout.sidebar_visible, sidebar_before);

    win.dispatch_ctrl_char('g');
    win.type_text("5:5");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(4, 4)
    );

    let rows = win.window.view.explorer.flattened_rows();
    assert!(rows.iter().any(|r| r.name == "math_utils.rs"));
}

#[test]
fn multi_language_highlight_and_word_wrap_config() {
    let ws = TempWorkspace::new();
    let samples = [
        ("app.cpp", "cpp", "int main() { return 0; }\n"),
        ("index.html", "html", "<!DOCTYPE html><html><body>Hi</body></html>\n"),
        ("styles.css", "css", "body { color: #ff00aa; }\n"),
        ("Cargo.toml", "toml", "[package]\nname = \"demo\"\n"),
        ("config.yaml", "yaml", "service:\n  port: 8080\n"),
    ];

    let reg = GrammarRegistry::new();
    let theme = ThemeService::new().current().clone();
    let mut win = E2eWindow::with_temp_workspace(&ws);

    for (rel, expected_id, content) in samples {
        let path = ws.write_file(rel, content);
        let g = reg.get_for_path(&path);
        assert_eq!(g.language_id(), expected_id);
        let mut hl = SyntaxHighlighter::new(g, theme.clone());
        let first_line = content.lines().next().unwrap_or("");
        let tokens = hl.get_line_tokens(0, first_line);
        assert!(tokens.iter().any(|t| t.scope != SyntaxScope::Plain));
        win.open_file_from_disk(rel);
    }

    win.window
        .config
        .update("editor.wordWrap", json!("on"), ConfigurationTarget::Workspace)
        .unwrap();
    win.window.sync_configuration();
    assert_eq!(win.active_editor().unwrap().word_wrap, WordWrapMode::On);
}

#[test]
fn utf8_crlf_find_replace_yaml_buffer() {
    let ws = TempWorkspace::new();
    let yaml_crlf = "greeting: \"café 🚀\"\r\nfallback: \"café\"\r\n";
    let yaml_path = ws.write_file("i18n.yaml", yaml_crlf);

    let reg = GrammarRegistry::new();
    assert_eq!(reg.get_for_path(&yaml_path).language_id(), "yaml");

    let mut hl = SyntaxHighlighter::for_language(
        "yaml",
        ThemeService::new().current().clone(),
        &reg,
    );
    let tokens = hl.get_line_tokens(0, "greeting: \"café 🚀\"\r");
    for span in tokens {
        assert!(
            "greeting: \"café 🚀\"\r".is_char_boundary(span.start)
                && "greeting: \"café 🚀\"\r".is_char_boundary(span.end)
        );
    }

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("i18n.yaml");
    win.dispatch_ctrl_char('h');
    win.type_text("café");
    let s = win.render();
    assert!(s.contains_text("1 of 2") || s.contains_text("2 of 2"));

    win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
    win.type_text("espresso");
    assert!(
        win.click_a11y_node("Replace All")
            || win.click_scene_text("Replace All")
            || win.click_scene_text("All")
    );

    let after = win.active_editor_text().unwrap();
    assert!(after.contains("espresso 🚀") && after.matches("espresso").count() == 2);

    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    win.dispatch_ctrl_char('z');
    assert_eq!(win.active_editor_text().unwrap(), yaml_crlf);
}

#[test]
fn keymap_to_command_pipeline() {
    let combo = KeyCombo::parse("ctrl+g").expect("parse ctrl+g");
    assert!(combo.modifiers.ctrl);
    let expr = ContextKeyExpr::parse("editorTextFocus && !editorReadonly").unwrap();
    let win = E2eWindow::new();
    win.window.context_keys.set_bool("editorTextFocus", true);
    win.window.context_keys.set_bool("editorReadonly", false);
    assert!(expr.evaluate(&win.window.context_keys));

    assert_eq!(
        win.window
            .keybindings
            .handle_key(&combo, &win.window.context_keys)
            .as_deref(),
        Some("workbench.action.gotoLine")
    );
    let before = win.window.view.layout.sidebar_visible;
    win.app
        .commands
        .execute("workbench.action.toggleSidebar", None)
        .unwrap();
    assert_ne!(win.window.view.layout.sidebar_visible, before);
}

#[tokio::test]
async fn multi_file_refactoring_session() {
    let ws = TempWorkspace::new();
    ws.write_file(
        "src/legacy.rs",
        "pub fn old_compute(v: i32) -> i32 { v * 2 }\npub fn caller() -> i32 { old_compute(21) }\n",
    );

    let mut win = E2eWindow::with_temp_workspace(&ws);
    assert!(win.window.language_bridge.is_some());

    win.window.view.focused_region = FocusedRegion::Sidebar;
    assert!(win.click_a11y_node("src") || win.click_scene_text("src"));
    assert!(win.click_a11y_node("legacy.rs") || win.click_scene_text("legacy.rs"));
    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("modern.rs");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(ws.exists("src/modern.rs") && !ws.exists("src/legacy.rs"));

    win.open_file_from_disk("src/modern.rs");
    win.dispatch_ctrl_char('h');
    win.type_text("old_compute");
    let find_scene = win.render();
    assert!(find_scene.contains_text("1 of 2") || find_scene.contains_text("2 of 2"));
    win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
    win.type_text("new_compute");
    assert!(
        win.click_a11y_node("Replace All")
            || win.click_scene_text("Replace All")
            || win.click_scene_text("All")
    );
    assert_eq!(
        win.active_editor_text().unwrap().matches("new_compute").count(),
        2
    );

    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    win.dispatch_ctrl_char('z');
    assert_eq!(
        win.active_editor_text().unwrap().matches("old_compute").count(),
        2
    );
    win.dispatch_ctrl_char('y');
    win.dispatch_ctrl_char('s');

    let saved = ws.read_file("src/modern.rs");
    assert!(saved.contains("new_compute") && !saved.contains("old_compute"));
}

#[test]
fn polyglot_code_navigation_and_syntax_highlighting() {
    let ws = TempWorkspace::new();
    let files = [
        (
            "main.go",
            "go",
            "package main\n\nfunc ComputeSum(a int, b int) int {\n\treturn a + b\n}\n\nfunc main() {\n\t_ = ComputeSum(2, 3)\n}\n",
        ),
        ("engine.cpp", "cpp", "#include <vector>\nint main() { return 0; }\n"),
        ("index.html", "html", "<html><body><h1>RustCode</h1></body></html>\n"),
        ("Cargo.toml", "toml", "[package]\nname = \"polyglot\"\nversion = \"0.1.0\"\n"),
        ("deploy.yaml", "yaml", "replicas: 3\nimage: \"rustcode:latest\"\n"),
    ];

    let reg = GrammarRegistry::new();
    let theme = ThemeService::new().current().clone();
    for (rel, expected_lang, body) in files {
        let p = ws.write_file(rel, body);
        let grammar = reg.get_for_path(&p);
        assert_eq!(grammar.language_id(), expected_lang);
        let mut hl = SyntaxHighlighter::new(grammar, theme.clone());
        let first_line = body.lines().next().unwrap_or("");
        let spans = hl.get_line_tokens(0, first_line);
        assert!(spans.iter().any(|s| s.scope != SyntaxScope::Plain));
    }

    let go_path = ws.path().join("main.go");
    let go_syms = search_document_symbols(&ws.read_file("main.go"), &go_path);
    assert!(go_syms.iter().any(|s| s.name == "ComputeSum"));

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("main.go");

    win.dispatch_ctrl_shift_char('o');
    win.type_text("ComputeSum");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(win.active_editor().unwrap().primary_position().line, 2);

    win.dispatch_ctrl_char('g');
    win.type_text("8:6");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert_eq!(
        win.active_editor().unwrap().primary_position(),
        Position::new(7, 5)
    );
}

#[test]
fn default_keymaps_grammars_and_node_compat_files_present() {
    let root = repo_root();
    let keymap_json =
        std::fs::read_to_string(root.join("resources/default-keymaps/linux.json")).unwrap();
    let kb = KeybindingService::new();
    kb.load_keybindings_json(&keymap_json).unwrap();
    assert!(kb.lookup_keybinding("actions.find").is_some());
    assert!(kb.lookup_keybinding("workbench.action.gotoLine").is_some());
    assert!(kb.lookup_keybinding("workbench.action.gotoSymbol").is_some());

    let reg = GrammarRegistry::new();
    for lang in ["go", "c", "cpp", "html", "css", "toml", "yaml"] {
        assert!(reg.get_by_id(lang).is_some(), "missing grammar {lang}");
    }

    for module in ["buffer", "url", "util", "os", "crypto", "child_process"] {
        assert!(
            root.join(format!("ext-host-js/node-compat/{module}.js"))
                .is_file(),
            "Missing node-compat/{module}.js"
        );
    }
}

#[test]
fn multi_language_web_and_systems_workspace_editing() {
    let ws = TempWorkspace::new();
    ws.write_file(
        "web/index.html",
        "<!DOCTYPE html>\n<html><body class=\"btn-old\">Hello</body></html>\n",
    );
    ws.write_file("web/styles.css", ".btn-old { color: #ffffff; }\n");
    ws.write_file("server.go", "package main\nfunc serve() {}\n");
    ws.write_file("Cargo.toml", "[package]\nname = \"web-sys\"\n");
    ws.write_file("deploy.yaml", "env: production\n");

    let reg = GrammarRegistry::new();
    for (rel, expected) in [
        ("web/index.html", "html"),
        ("web/styles.css", "css"),
        ("server.go", "go"),
        ("Cargo.toml", "toml"),
        ("deploy.yaml", "yaml"),
    ] {
        assert_eq!(reg.get_for_path(&ws.path().join(rel)).language_id(), expected);
    }

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window
        .config
        .update("editor.wordWrap", json!("on"), ConfigurationTarget::Workspace)
        .unwrap();
    win.window.sync_configuration();

    let rows = win.window.view.explorer.flattened_rows();
    assert!(rows.iter().any(|r| r.name == "Cargo.toml"));
    assert!(rows.iter().any(|r| r.name == "server.go"));

    for rel in ["web/index.html", "web/styles.css"] {
        let uri = win.open_file_from_disk(rel);
        let decoded = file_uri_to_path(&uri);
        assert!(paths_equivalent(&decoded, &ws.path().join(rel)));

        win.dispatch_ctrl_char('h');
        win.type_text("btn-old");
        win.dispatch_key(KeyCode::Tab, Modifiers::none(), None);
        win.type_text("btn-primary");
        assert!(
            win.click_a11y_node("Replace All")
                || win.click_scene_text("Replace All")
                || win.click_scene_text("All")
        );
        win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
        win.dispatch_ctrl_char('s');

        let updated_disk = ws.read_file(rel);
        assert!(updated_disk.contains("btn-primary") && !updated_disk.contains("btn-old"));
    }

    let a11y = win.accessibility_tree();
    assert!(!a11y.find_by_role(AccessibleRole::TextEditor).is_empty());
}

// ============================================================================
// Extension-to-Language Parity, Daily Ops, Encodings, Ripgrep, TextMate & Tree-sitter
// ============================================================================

#[tokio::test]
async fn unified_map_ext_to_lang_id_parity() {
    let ws = TempWorkspace::new();
    let (bridge, _rpc) = create_bridge_with_root(ws.path());

    let cases: &[(&str, &str)] = &[
        ("file.hh", "cpp"),
        ("file.hxx", "cpp"),
        ("file.hpp", "cpp"),
        ("file.cc", "cpp"),
        ("file.cpp", "cpp"),
        ("file.CPP", "cpp"),
        ("notes.txt", "plaintext"),
        ("notes.TXT", "plaintext"),
        ("notes.text", "plaintext"),
        ("app.log", "plaintext"),
        ("README", "plaintext"),
        ("unknown.xyz", "plaintext"),
        ("run.sh", "shellscript"),
        ("run.bash", "shellscript"),
        ("lib.rs", "rust"),
        ("lib.RS", "rust"),
        ("index.js", "javascript"),
        ("index.mjs", "javascript"),
        ("index.cjs", "javascript"),
        ("app.ts", "typescript"),
        ("app.mts", "typescript"),
        ("app.cts", "typescript"),
        ("script.py", "python"),
        ("main.go", "go"),
        ("drv.c", "c"),
        ("drv.h", "c"),
        ("page.html", "html"),
        ("page.htm", "html"),
        ("style.css", "css"),
        ("Cargo.toml", "toml"),
        ("ci.yaml", "yaml"),
        ("ci.yml", "yaml"),
        ("pkg.json", "json"),
        ("doc.md", "markdown"),
    ];

    for &(filename, expected_lang) in cases {
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        assert_eq!(map_ext_to_lang_id(ext), expected_lang);

        let disk_path = ws.write_file(filename, "content\n");
        let fs_svc = FileSystemService::new();
        let doc = TextDocument::open_sync(&fs_svc, &disk_path).expect("TextDocument::open_sync");
        assert_eq!(doc.language_id, expected_lang);

        let rpc_doc = bridge
            .handle_rpc_message(
                "workspace.openTextDocument",
                &json!({ "uri": ws.file_uri(filename) }),
            )
            .await
            .expect("openTextDocument RPC");
        assert_eq!(rpc_doc["languageId"].as_str(), Some(expected_lang));
    }
}

#[test]
fn editor_daily_ops_unicode_encodings_and_window_interactions() {
    let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
    let font = FontMetrics::default_monospace();
    let clip = Arc::new(InMemoryClipboardBackend::new());
    let clip_r = Arc::clone(&clip);
    let clip_w = Arc::clone(&clip);

    // Clipboard & empty-selection line copy/cut/paste
    let mut ed = EditorView::from_str("alpha\nbeta\ngamma\n").with_clipboard_callbacks(
        Arc::new(move || clip_r.read_text().ok()),
        Arc::new(move |s| {
            let _ = clip_w.write_text(s);
        }),
    );
    ed.cursor_state.set_primary(Position::new(1, 2));
    ed.copy();
    assert_eq!(clip.read_text().unwrap(), "beta\n");
    ed.cursor_state.set_primary(Position::new(0, 1));
    ed.paste();
    assert_eq!(ed.text(), "beta\nalpha\nbeta\ngamma\n");
    assert!(ed.undo());
    ed.cursor_state.set_primary(Position::new(1, 1));
    ed.cut();
    assert_eq!(ed.text(), "alpha\ngamma\n");
    assert!(ed.undo());
    assert_eq!(ed.text(), "alpha\nbeta\ngamma\n");

    // Mouse drag + double-click + triple-click
    let mut mouse_ed = EditorView::from_str("hello_world second\nthird\n");
    let text_x = bounds.min_x() + mouse_ed.gutter_width(&font) + 8.0;
    let p0 = Point::new(text_x, 4.0);
    let p5 = Point::new(text_x + 5.0 * font.char_width, 4.0);
    mouse_ed.handle_event(&InputEvent::MouseDown(MouseEvent::new(p0, MouseButton::Left)), bounds);
    mouse_ed.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: p5 }), bounds);
    mouse_ed.handle_event(&InputEvent::MouseUp(MouseEvent::new(p5, MouseButton::Left)), bounds);
    assert_eq!(mouse_ed.cursor_state.primary().end(), Position::new(0, 5));

    let p_word = Point::new(text_x + 3.0 * font.char_width, 4.0);
    mouse_ed.handle_event(
        &InputEvent::MouseDown(MouseEvent::new(p_word, MouseButton::Left).with_click_count(2)),
        bounds,
    );
    assert_eq!(mouse_ed.cursor_state.primary().end(), Position::new(0, 11));
    mouse_ed.handle_event(
        &InputEvent::MouseDown(MouseEvent::new(p_word, MouseButton::Left).with_click_count(3)),
        bounds,
    );
    assert_eq!(mouse_ed.cursor_state.primary().end(), Position::new(1, 0));

    // Scrollbar drag
    let mut big = String::new();
    for i in 0..150 {
        big.push_str(&format!(
            "line_{i:03}_wide_content_exceeding_width_1234567890_abcdef\n"
        ));
    }
    let mut scroll_ed = EditorView::from_str(&big);
    let sm_bounds = Rect::from_xywh(0.0, 0.0, 500.0, 300.0);
    let gw = scroll_ed.gutter_width(&font);
    let vtrack = scroll_ed.vertical_scrollbar_rect(sm_bounds, gw).unwrap();
    scroll_ed.handle_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(vtrack.min_x() + 3.0, vtrack.min_y() + 8.0),
            MouseButton::Left,
        )),
        sm_bounds,
    );
    scroll_ed.handle_event(
        &InputEvent::MouseMove(MouseMoveEvent {
            position: Point::new(vtrack.min_x() + 3.0, vtrack.max_y() - 8.0),
        }),
        sm_bounds,
    );
    assert!(scroll_ed.scroll_top > 20.0);
    scroll_ed.handle_event(
        &InputEvent::MouseUp(MouseEvent::new(
            Point::new(vtrack.min_x() + 3.0, vtrack.max_y() - 8.0),
            MouseButton::Left,
        )),
        sm_bounds,
    );

    // Comments, auto-closing brackets, right-click context menu
    let registry = GrammarRegistry::new();
    let dark = ThemeService::default_dark_theme();
    let mut ops_ed = EditorView::from_str("let a = 1;\nlet b = 2;\n");
    ops_ed.set_language("rust", dark.clone(), &registry);
    let ctrl_slash = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('/'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    ops_ed.handle_event(&ctrl_slash, bounds);
    assert!(ops_ed.text().starts_with("// "));
    ops_ed.handle_event(&ctrl_slash, bounds);
    assert_eq!(ops_ed.text(), "let a = 1;\nlet b = 2;\n");

    let mut bracket_ed = EditorView::from_str("");
    bracket_ed.handle_event(&key_down(KeyCode::Char('('), Modifiers::none()), bounds);
    assert_eq!(bracket_ed.text(), "()");
    bracket_ed.handle_event(&key_down(KeyCode::Char(')'), Modifiers::none()), bounds);
    assert_eq!(bracket_ed.text(), "()");
    bracket_ed.handle_event(&key_down(KeyCode::ArrowLeft, Modifiers::none()), bounds);
    bracket_ed.handle_event(&key_down(KeyCode::Backspace, Modifiers::none()), bounds);
    assert_eq!(bracket_ed.text(), "");

    let mut ctx_ed = EditorView::from_str("let z = 1;\n");
    ctx_ed.handle_event(
        &InputEvent::MouseDown(MouseEvent::new(Point::new(100.0, 10.0), MouseButton::Right)),
        bounds,
    );
    assert!(ctx_ed.context_menu.is_visible);
    let menu_rect = ctx_ed.context_menu.compute_bounds(bounds).unwrap();
    let go_def_pt = Point::new(
        menu_rect.min_x() + 20.0,
        menu_rect.min_y()
            + rustcode_editor::EditorContextMenu::PADDING_Y
            + 3.5 * rustcode_editor::EditorContextMenu::ITEM_HEIGHT,
    );
    ctx_ed.handle_event(
        &InputEvent::MouseDown(MouseEvent::new(go_def_pt, MouseButton::Left)),
        bounds,
    );
    assert!(matches!(
        ctx_ed.take_last_action(),
        Some(EditorAction::GoToDefinition(_))
    ));

    // Grapheme navigation & unicode-width CJK visual alignment
    let mut g_ed = EditorView::from_str("e\u{0301}👨‍👩‍👧‍👦🇺🇸z");
    g_ed.move_cursor_right(false);
    assert_eq!(g_ed.primary_position(), Position::new(0, 2));
    g_ed.move_cursor_right(false);
    assert_eq!(g_ed.primary_position(), Position::new(0, 13));
    g_ed.delete_backwards();
    assert_eq!(g_ed.text(), "e\u{0301}🇺🇸z");

    let mut w_ed = EditorView::from_str("中文a\n012345\n");
    w_ed.cursor_state.set_primary(Position::new(0, 2));
    let mut scene = Scene::new();
    w_ed.render(bounds, &WorkbenchThemeStyles::from_theme(&dark), &font, &mut scene);
    let expected_x = bounds.min_x() + w_ed.gutter_width(&font) + 8.0 + 4.0 * font.char_width;
    assert!(scene.quads().iter().any(|q| {
        (q.bounds.width() - 2.0).abs() < 0.1 && (q.bounds.min_x() - expected_x).abs() < 0.5
    }));
    w_ed.move_cursor_down(false);
    assert_eq!(w_ed.primary_position(), Position::new(1, 4));

    // encoding_rs multi-encoding decode/save & NUL binary rejection
    let ws = TempWorkspace::new();
    let fs_svc = FileSystemService::new();
    let utf16_path = ws.write_bytes("utf16.txt", &TextEncoding::Utf16Le.encode("héllo 日本語"));
    let doc16 = TextDocument::open_with_encoding_sync(&fs_svc, &utf16_path, None).unwrap();
    assert_eq!(doc16.encoding, TextEncoding::Utf16Le);
    assert_eq!(doc16.text(), "héllo 日本語");

    let (win_bytes, _, _) = WINDOWS_1252.encode("café");
    let win_path = ws.write_bytes("win1252.txt", &win_bytes);
    let doc_win =
        TextDocument::open_with_encoding_sync(&fs_svc, &win_path, Some(TextEncoding::Windows1252))
            .unwrap();
    assert_eq!(doc_win.text(), "café");

    let (sjis_bytes, _, _) = SHIFT_JIS.encode("テスト");
    let sjis_path = ws.write_bytes("sjis.txt", &sjis_bytes);
    let mut doc_sjis = TextDocument::open_with_encoding_sync(&fs_svc, &sjis_path, None).unwrap();
    assert_eq!(doc_sjis.encoding, TextEncoding::ShiftJis);
    assert_eq!(doc_sjis.text(), "テスト");
    doc_sjis
        .save_with_encoding_sync(&fs_svc, TextEncoding::Utf8Bom)
        .unwrap();
    assert_eq!(&std::fs::read(&sjis_path).unwrap()[..3], &[0xEF, 0xBB, 0xBF]);

    let bin_path = ws.write_bytes("bin.dat", b"ELF\x00\x01\x02");
    assert!(TextDocument::open_with_encoding_sync(&fs_svc, &bin_path, None).is_err());
}

#[test]
fn ripgrep_search_replace_nucleo_textmate_and_treesitter() {
    let ws = TempWorkspace::new();
    ws.write_file(".gitignore", "ignored_dir/\n");
    ws.write_file("ignored_dir/secret.rs", "let target_sym = 0;\n");
    ws.write_file("src/alpha.rs", "fn old_1() {}\nfn old_2() {}\n");
    ws.write_file("src/beta.txt", "let old_3 = 30;\n");
    ws.write_file(".hidden.rs", "let old_hidden = 40;\n");

    let folders = vec![WorkspaceFolder {
        name: "ws".to_string(),
        path: ws.path().to_path_buf(),
        uri: path_to_file_uri(ws.path()),
        index: 0,
    }];

    // ripgrep honors .gitignore, hidden rules, globs, and rejects invalid regex cleanly
    let q_rs = SearchQuery {
        query: r"old_(\d+)".to_string(),
        is_regex: true,
        files_to_include: vec!["*.rs".to_string()],
        ..Default::default()
    };
    let found = search_text(&folders, &q_rs);
    assert_eq!(found.total_matches, 2);
    assert!(try_search_text(
        &folders,
        &SearchQuery {
            query: "[unclosed(".to_string(),
            is_regex: true,
            ..Default::default()
        }
    )
    .is_err());

    // Workspace replace with regex capture group `$1`
    let rep = replace_in_workspace(&folders, &q_rs, "new_$1").unwrap();
    assert_eq!(rep.files_modified, 1);
    assert_eq!(rep.total_replacements, 2);
    assert_eq!(ws.read_file("src/alpha.rs"), "fn new_1() {}\nfn new_2() {}\n");
    assert_eq!(ws.read_file("src/beta.txt"), "let old_3 = 30;\n");

    // nucleo fuzzy ranking in CommandPalette & workspace search_files / search_workspace_symbols
    let files = search_files(&folders, "alpha", 100);
    assert!(files.iter().any(|p| p.ends_with("alpha.rs")));
    let syms = search_workspace_symbols(&folders, "new_1");
    assert!(syms.iter().any(|s| s.name == "new_1"));

    let mut palette = CommandPalette::new();
    palette.set_items(vec![
        PaletteItem::command("scattered", "Open Foo Bar Baz File", None, None),
        PaletteItem::command("exact", "openFile", None, None),
    ]);
    palette.open_mode(QuickInputMode::Command);
    palette.set_query(">openFile");
    assert_eq!(palette.results()[0].command_id, "exact");
    palette.set_query(">🚀");

    // TextMate .tmLanguage (XML plist) + .tmLanguage.json + malformed regex safety
    let tm_json = r#"{
        "name": "DemoLang",
        "scopeName": "source.demolang",
        "patterns": [
            { "match": "\\b(let|fn)\\b", "name": "keyword.control.demo" },
            { "begin": "\"", "end": "\"", "name": "string.quoted.double.demo" },
            { "match": "(?invalid", "name": "invalid.regex.demo" }
        ]
    }"#;
    let tm_plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>name</key><string>PlistLang</string>
    <key>scopeName</key><string>source.plistlang</string>
    <key>patterns</key>
    <array>
        <dict>
            <key>match</key><string>//.*$</string>
            <key>name</key><string>comment.line.double-slash.plist</string>
        </dict>
    </array>
</dict>
</plist>"#;
    let g_json = Arc::new(TextMateGrammar::from_json_str(tm_json, "demolang", &["demo"]).unwrap());
    let g_plist = Arc::new(
        TextMateGrammar::from_plist_bytes(tm_plist.as_bytes(), "plistlang", &["plst"]).unwrap(),
    );

    let mut reg = GrammarRegistry::new();
    assert_eq!(reg.get_by_id("rust").unwrap().language_id(), "rust");
    reg.register_textmate(g_json);
    reg.register_textmate(g_plist);

    let theme = ThemeService::default_dark_theme();
    let mut hl_tm = SyntaxHighlighter::for_language("demolang", theme.clone(), &reg);
    let spans = hl_tm.get_line_tokens(0, "fn greet() { \"hi\" }");
    assert!(spans.iter().any(|s| s.scope == SyntaxScope::KeywordControl));
    assert!(spans.iter().any(|s| s.scope == SyntaxScope::StringQuoted));

    let mut hl_plist = SyntaxHighlighter::for_language("plistlang", theme.clone(), &reg);
    let c_spans = hl_plist.get_line_tokens(0, "// comment line");
    assert!(c_spans.iter().any(|s| s.scope == SyntaxScope::CommentLine));

    // desktop feature: tree-sitter incremental highlighting
    #[cfg(feature = "desktop")]
    {
        for lang in ["rust", "javascript", "typescript", "python", "json"] {
            assert!(TreeSitterEngine::supports_language(lang));
        }
        let mut ed = EditorView::from_str("fn main() {\n\n    let val = 10;\n}\n");
        ed.set_language("rust", theme, &reg);
        ed.cursor_state.set_primary(Position::new(1, 0));
        ed.insert_text("/* ");
        let line2 = ed.buffer.read().get_line_content(2).unwrap();
        let mut hl = ed.syntax_highlighter.lock();
        let comment_tokens = hl.as_mut().unwrap().get_line_tokens(2, &line2);
        assert!(
            comment_tokens
                .iter()
                .all(|t| matches!(t.scope, SyntaxScope::Comment | SyntaxScope::CommentBlock)),
            "expected incremental tree-sitter comment tokens, got {comment_tokens:?}"
        );
        drop(hl);
        assert!(ed.undo());
        let line2_back = ed.buffer.read().get_line_content(2).unwrap();
        let mut hl = ed.syntax_highlighter.lock();
        let code_tokens = hl.as_mut().unwrap().get_line_tokens(2, &line2_back);
        assert!(code_tokens.iter().any(|t| t.scope == SyntaxScope::Keyword));
    }
}

#[test]
fn one_dark_pro_theme_and_textmate_grammar() {
    let ws = TempWorkspace::new();
    let exts = ws.mkdir_all("extensions");

    let ext_dir = write_unpacked_extension(
        &exts,
        "zhuangtongfa.material-theme",
        json!({
            "name": "OneDark-Pro",
            "publisher": "zhuangtongfa",
            "version": "3.17.0",
            "activationEvents": ["*"],
            "contributes": {
                "themes": [{
                    "label": "One Dark Pro",
                    "uiTheme": "vs-dark",
                    "path": "./themes/OneDark-Pro.json"
                }],
                "languages": [{
                    "id": "onedarkdemo",
                    "extensions": [".odp"]
                }],
                "grammars": [{
                    "language": "onedarkdemo",
                    "scopeName": "source.odp",
                    "path": "./syntaxes/odp.tmLanguage.json"
                }]
            }
        }),
        &[
            (
                "themes/OneDark-Pro.json",
                r##"{
                    "name": "One Dark Pro",
                    "type": "dark",
                    "colors": {
                        "editor.background": "#282c34",
                        "editor.foreground": "#abb2bf"
                    },
                    "tokenColors": [
                        { "scope": "keyword.control", "settings": { "foreground": "#c678dd" } },
                        { "scope": "string.quoted", "settings": { "foreground": "#98c379" } },
                        { "scope": "comment.line", "settings": { "foreground": "#5c6370", "fontStyle": "italic" } }
                    ]
                }"##,
            ),
            (
                "syntaxes/odp.tmLanguage.json",
                r#"{
                    "name": "OneDarkDemo",
                    "scopeName": "source.odp",
                    "patterns": [
                        { "match": "//.*$", "name": "comment.line.double-slash.odp" },
                        { "match": "\\b(return|if|else)\\b", "name": "keyword.control.odp" },
                        { "begin": "\"", "end": "\"", "name": "string.quoted.double.odp" }
                    ]
                }"#,
            ),
        ],
    );

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let mut themes = ThemeService::new();
    load_extension_themes(&mut themes, &loader);
    themes.set_theme_by_name("One Dark Pro").unwrap();

    let active_theme = themes.current().clone();
    assert_eq!(
        WorkbenchThemeStyles::from_theme(&active_theme).editor_background,
        Rgba::from_hex("#282c34").unwrap()
    );

    let tm_path = ext_dir.join("syntaxes/odp.tmLanguage.json");
    let tm = Arc::new(TextMateGrammar::from_file(&tm_path, "onedarkdemo", &["odp"]).unwrap());
    let mut reg = GrammarRegistry::new();
    reg.register_textmate(tm);

    let mut hl = SyntaxHighlighter::for_language("onedarkdemo", active_theme.clone(), &reg);
    let spans = hl.get_line_tokens(0, "return \"ok\" // note");
    assert!(spans.iter().any(|s| s.scope == SyntaxScope::KeywordControl));
    assert!(spans.iter().any(|s| s.scope == SyntaxScope::StringQuoted));
    assert!(spans.iter().any(|s| s.scope == SyntaxScope::CommentLine));

    let mut ed = EditorView::from_str("return \"ok\" // note\n");
    ed.set_language("onedarkdemo", active_theme, &reg);
    let mut win = WorkbenchWindow::default();
    win.theme = themes;
    win.open_file("file:///demo.odp", "demo.odp", "return \"ok\" // note\n", false);
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = win.render(&mut surface);
    assert!(scene.contains_text("return"));
}

// ============================================================================
// Snippets, Language Configuration, Sticky Scroll, Rainbow Brackets & 100 MB Virtualization
// ============================================================================

#[test]
fn textmate_snippets_variables_transforms_mirrors_and_session() {
    let ctx = SnippetContext::from_editor(
        Some(Path::new("/repo/src/user_service.rs")),
        14,
        "    ",
        "old_val",
        "user_service",
        "clipped",
    );
    let tpl = "// $TM_FILENAME_BASE -> ${TM_FILENAME_BASE/(_)/-/g}\npub fn ${1:compute_total}(mode: ${2|fast,accurate|}) {\n    let tag = \"${1/(.*)/${1:/upcase}/}\";\n    $0\n}";
    let expanded = expand_snippet_with_context(tpl, &ctx);
    assert!(expanded.text.contains("// user_service -> user-service"));
    assert!(expanded.text.contains("let tag = \"COMPUTE_TOTAL\";"));

    let mut ed = EditorView::from_str("");
    assert!(ed.insert_snippet(tpl, Some(ctx)));
    let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);

    ed.handle_event(&key_down(KeyCode::Char('s'), Modifiers::none()), bounds);
    ed.handle_event(&key_down(KeyCode::Char('u'), Modifiers::none()), bounds);
    ed.handle_event(&key_down(KeyCode::Char('m'), Modifiers::none()), bounds);
    assert!(ed.text().contains("pub fn sum(mode: fast)"));
    assert!(ed.text().contains("let tag = \"SUM\";"));

    ed.handle_event(&key_down(KeyCode::Tab, Modifiers::none()), bounds);
    assert_eq!(
        ed.snippet_session
            .as_ref()
            .and_then(|s| s.active_group_ref())
            .map(|g| g.index),
        Some(2)
    );
    ed.handle_event(&key_down(KeyCode::Tab, Modifiers::none()), bounds);
    assert_eq!(
        ed.snippet_session
            .as_ref()
            .and_then(|s| s.active_group_ref())
            .map(|g| g.index),
        Some(0)
    );
    ed.handle_event(&key_down(KeyCode::Tab, Modifiers::none()), bounds);
    assert!(ed.snippet_session.is_none());
}

#[test]
fn extension_language_configuration_and_snippets() {
    let ws = TempWorkspace::with_prefix("e2e_lang_cfg");
    let ext_dir = ws.mkdir_all("ext");
    ws.write_file(
        "ext/snippets/custom.json",
        r#"{
            // JSONC comment allowed
            "Banner": { "prefix": "ban", "body": ["// === $1 ===", "$0"], "description": "Banner" },
        }"#,
    );
    ws.write_file(
        "ext/language-configuration.json",
        r###"{
            "comments": { "lineComment": "##" },
            "surroundingPairs": [["(", ")"], ["[", "]"]],
            "indentationRules": { "increaseIndentPattern": ":\\s*$" }
        }"###,
    );
    ws.write_file(
        "ext/package.json",
        r#"{
            "name": "custom-lang-ext",
            "publisher": "E2E",
            "version": "1.0.0",
            "contributes": {
                "languages": [{ "id": "customlang", "configuration": "./language-configuration.json" }],
                "snippets": [{ "language": "customlang", "path": "./snippets/custom.json" }]
            }
        }"#,
    );

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();

    let mut snip_reg = SnippetRegistry::new();
    rustcode_app::runtime::load_extension_snippets(&mut snip_reg, &loader);
    assert_eq!(snip_reg.snippets_for_language("customlang").len(), 1);

    let mut lc_reg = LanguageConfigurationRegistry::new();
    rustcode_app::runtime::load_extension_language_configs(&mut lc_reg, &loader);
    let lc: LanguageConfiguration = lc_reg.get("customlang").unwrap().clone();

    let mut ed = EditorView::from_str("rule:\n");
    ed.set_language(
        "customlang",
        ThemeService::default_dark_theme(),
        &GrammarRegistry::new(),
    );
    ed.set_language_config(Some(lc));
    let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
    ed.handle_event(
        &key_down(
            KeyCode::Char('/'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ),
        bounds,
    );
    assert!(ed.text().starts_with("## "));
}

#[test]
fn sticky_scroll_rainbow_brackets_and_100mb_virtualization() {
    let mut ed = EditorView::from_str(
        "fn outer() {\n    if true {\n        let a = ((1 + 2));\n        let b = 3;\n        let c = 4;\n        let d = 5;\n    }\n}\n",
    );
    ed.set_language("rust", ThemeService::default_dark_theme(), &GrammarRegistry::new());
    ed.set_sticky_scroll_enabled(true);
    ed.set_bracket_pair_colorization(true);
    ed.set_bracket_pair_guides(true);
    ed.scroll_top = 3.0;
    let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);
    let font = FontMetrics::default_monospace();
    let mut scene = Scene::new();
    ed.render(bounds, &WorkbenchThemeStyles::dark_default(), &font, &mut scene);
    assert!(scene.contains_text("fn outer() {"));

    let line = "pub fn perf_item(x: u64) -> u64 { x.wrapping_mul(7).wrapping_add(3) }\n";
    let target_bytes = 100 * 1024 * 1024;
    let count = target_bytes / line.len() + 1;
    let big_str = line.repeat(count);
    assert!(big_str.len() >= target_bytes);

    let mut pt = PieceTable::from_str(&big_str);
    drop(big_str);
    assert!(pt.len() >= LARGE_FILE_BYTE_THRESHOLD);
    assert!(pt.line_count() >= LARGE_FILE_LINE_THRESHOLD);

    let mid_off = pt.floor_char_boundary(pt.len() / 2);
    let pos = pt.offset_to_position(mid_off);
    assert_eq!(pt.position_to_offset(pos.0, pos.1), mid_off);
    pt.insert(mid_off, "/*100mb*/");
    assert_eq!(pt.get_range(mid_off, mid_off + 9), "/*100mb*/");
    assert_eq!(pt.delete(mid_off, 9), "/*100mb*/");

    let (_ctx, mut win) = create_test_window();
    let uri = "file:///large_100mb.rs";
    win.view.editor_area.open_file(uri, "large_100mb.rs", "", false);
    if let Some(ed_large) = win.view.editor_area.active_editor_mut() {
        *ed_large.buffer.write() = pt;
        assert!(ed_large.is_large_file());
        ed_large.scroll_top = 500_000.0;
    }
    let big_scene = render_window_scene(&win, 1280.0, 800.0);
    assert!(big_scene.glyph_runs().len() < 4_000);
    assert!(big_scene.contains_text("perf_item"));

    let _ = Position::new(0, 0);
    let _ = Point::new(0.0, 0.0);
}

#[test]
fn adversarial_malformed_snippets_and_path_traversal_guards() {
    let ctx = SnippetContext::from_editor(None, 0, "", "", "", "");
    let weird = expand_snippet_with_context("${unclosed ${1/[broken/repl/g} $0 ${TM_YEAR}", &ctx);
    assert!(!weird.text.is_empty());

    let mut ed = EditorView::from_str("");
    assert!(ed.insert_snippet("fn ${1:name}() { $0 }", Some(ctx)));
    let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
    for _ in 0..15 {
        ed.handle_event(&key_down(KeyCode::Backspace, Modifiers::none()), bounds);
    }
    ed.handle_event(&key_down(KeyCode::Escape, Modifiers::none()), bounds);
    assert!(ed.snippet_session.is_none());

    let empty_exp = expand_snippet_with_context("plain text", &SnippetContext::default());
    assert!(SnippetSession::from_expanded(0, empty_exp).is_none());

    let ws = TempWorkspace::with_prefix("e2e_snip_traversal");
    ws.write_file("secret.json", r#"{ "Bad": { "prefix": "bad", "body": "bad" } }"#);
    ws.write_file("secret-lc.json", r#"{ "comments": { "lineComment": "!!" } }"#);
    let ext_dir = ws.mkdir_all("ext");
    ws.write_file(
        "ext/package.json",
        r#"{
            "name": "evil-ext",
            "publisher": "BadPub",
            "version": "1.0.0",
            "contributes": {
                "languages": [{ "id": "evillang", "configuration": "../secret-lc.json" }],
                "snippets": [{ "language": "evillang", "path": "../secret.json" }]
            }
        }"#,
    );
    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();

    let mut snip_reg = SnippetRegistry::new();
    rustcode_app::runtime::load_extension_snippets(&mut snip_reg, &loader);
    assert!(snip_reg.snippets_for_language("evillang").is_empty());

    let mut lc_reg = LanguageConfigurationRegistry::new();
    rustcode_app::runtime::load_extension_language_configs(&mut lc_reg, &loader);
    assert!(lc_reg.get("evillang").is_none());
}

#[test]
fn adversarial_100mb_utf8_edits_and_stale_ipc_recovery() {
    let utf8_line = "fn テスト() { let msg = \"🚀\"; }\n";
    let target_bytes = 100 * 1024 * 1024;
    let payload = utf8_line.repeat(target_bytes / utf8_line.len() + 1);
    let mut pt = PieceTable::from_str(&payload);
    drop(payload);

    let mid = pt.len() / 2;
    let safe_mid = pt.floor_char_boundary(mid);
    let (line, col) = pt.offset_to_position(safe_mid);
    assert_eq!(pt.position_to_offset(line, col), safe_mid);
    pt.insert(safe_mid, "α");
    assert_eq!(pt.get_range(safe_mid, safe_mid + "α".len()), "α");
    assert_eq!(pt.delete(safe_mid, "α".len()), "α");

    let ws = TempWorkspace::with_prefix("e2e_stale_ipc");
    let ipc_dir = ws.mkdir_all("stale_ipc");
    #[cfg(windows)]
    std::fs::write(
        ipc_dir.join("rustcode-ipc.lock"),
        r#"{"port":1,"token":"stale","pid":999999}"#,
    )
    .unwrap();

    let req = OpenRequest {
        paths: vec![PathBuf::from("fresh.rs")],
        goto: Vec::new(),
        new_window: false,
        reuse_window: false,
    };
    let bound = SingleInstanceIpc::try_bind_or_forward(&ipc_dir, &req, None).unwrap();
    assert!(matches!(bound, SingleInstanceBind::Leader(_)));
    drop(bound);
}
