//! Editor feature end-to-end integration tests (buffers, syntax, LSP, formatting,
//! notebooks, minimap/breadcrumbs, multi-cursor, folding, word wrap, split panes).

use rustcode_app::RustCodeContext;
use rustcode_base::context_key::ContextKeyService;
use rustcode_editor::model::piece_table::PieceTable;
use rustcode_editor::model::undo_redo::{TextEdit, UndoRedoStack};
use rustcode_platform::commands::CommandRegistry;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::keybindings::{KeyCombo, KeybindingService, Modifiers};
use rustcode_platform::render::{
    EventResult, FontMetrics, InputEvent, KeyCode, KeyEvent, MockRenderSurface, MouseButton,
    MouseEvent, Point, Rect,
};
use rustcode_platform::theme::ThemeService;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn test_end_to_end_editor_and_platform_integration() {
    // 1. Initialize platform configuration
    let config = ConfigurationService::new();
    let font_size: u32 = config.get("editor.fontSize").unwrap();
    assert_eq!(font_size, 14);

    // 2. Initialize text buffer and edit
    let mut buffer = PieceTable::from_str("fn main() {\n    println!(\"RustCode\");\n}\n");
    let mut undo_stack = UndoRedoStack::new();

    assert_eq!(buffer.line_count(), 4);
    assert_eq!(
        buffer.get_line_content(1),
        Some("    println!(\"RustCode\");".to_string())
    );

    // Make an edit: replace println text
    buffer.insert(12, "let vibe = true;\n    ");
    undo_stack.push_edit(TextEdit::insert(12, "let vibe = true;\n    "));
    assert_eq!(buffer.line_count(), 5);

    // Undo edit
    undo_stack.undo(&mut buffer);
    assert_eq!(buffer.line_count(), 4);

    // Redo edit
    undo_stack.redo(&mut buffer);
    assert_eq!(buffer.line_count(), 5);

    // 3. Initialize Keybinding and Context Key Service
    let keybindings = KeybindingService::new();
    let ctx = ContextKeyService::new();
    ctx.set_bool("editorTextFocus", true);

    let keymap_json = r#"[
        {
            "key": "ctrl+b",
            "command": "workbench.action.toggleSidebar"
        },
        {
            "key": "ctrl+k ctrl+c",
            "command": "editor.action.commentLine",
            "when": "editorTextFocus"
        }
    ]"#;
    keybindings.load_keybindings_json(keymap_json).unwrap();

    let b_combo = KeyCombo::parse("ctrl+b").unwrap();
    assert_eq!(
        keybindings.handle_key(&b_combo, &ctx),
        Some("workbench.action.toggleSidebar".to_string())
    );

    // 4. Initialize Command Registry and execute command
    let commands = CommandRegistry::new();
    let _sub = commands.register("workbench.action.toggleSidebar", |_| {
        Ok(json!({ "status": "sidebar_toggled" }))
    });

    let res = commands.execute("workbench.action.toggleSidebar", None).unwrap();
    assert_eq!(res, json!({ "status": "sidebar_toggled" }));

    // 5. Theme loading verification
    let theme_json = include_str!("../../../resources/default-themes/dark_plus.json");
    let theme = ThemeService::parse_theme_json(theme_json).unwrap();
    assert_eq!(theme.name, "Dark+ (default dark)");
    assert_eq!(
        theme.colors.get("editor.background"),
        Some(&"#1e1e1e".to_string())
    );
}

#[tokio::test]
async fn test_end_to_end_syntax_highlighting_and_file_io() {
    use rustcode_editor::{AutoSaveConfig, AutoSaveMode, AutoSaveService, TextDocument};
    use rustcode_platform::fs::{FileConflict, FileSystemService};
    use rustcode_platform::render::Rgba;
    use std::sync::Arc;
    use parking_lot::RwLock;


    let tmp_dir = std::env::temp_dir().join(format!("rustcode_e2e_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let file_path = tmp_dir.join("main.rs");
    let uri = format!("file://{}", file_path.display());

    let fs = FileSystemService::new();
    let initial_code = "/* multi-line\n   comment */\npub fn add(a: i32, b: i32) -> i32 {\n    let sum_π = a + b;\n    sum_π\n}\n";

    // 1. Write file atomically
    let meta = fs.write_atomic(&file_path, initial_code).await.unwrap();
    assert_eq!(meta.size, initial_code.len() as u64);

    // 2. Open file in document model
    let doc = Arc::new(RwLock::new(TextDocument::open_async(&file_path).await.unwrap()));
    assert!(!doc.read().is_dirty);
    assert_eq!(doc.read().language_id, "rust");

    // 3. Set up auto-save service
    let mut auto_save = AutoSaveService::new(AutoSaveConfig {
        mode: AutoSaveMode::OnFocusChange,
        delay: std::time::Duration::from_millis(50),
    });
    auto_save.register(doc.clone());

    // 4. Create workbench window and open file with syntax highlighting
    let app = RustCodeContext::new();
    let mut window = app.create_window();
    window.open_file(&uri, "main.rs", initial_code, false);


    // 5. Render window to mock surface
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = window.render(&mut surface);

    // Verify syntax colors present: keyword purple (#C586C0) and comment green (#6A9955)
    let keyword_color = Rgba::from_hex("#C586C0").unwrap();
    let comment_color = Rgba::from_hex("#6A9955").unwrap();
    assert!(scene.glyph_runs().iter().any(|r| r.color == keyword_color));
    assert!(scene.glyph_runs().iter().any(|r| r.color == comment_color));
    assert!(scene.contains_text("pub fn add"));
    assert!(scene.contains_text("sum_π"));

    // 6. Edit file in editor
    let editor = window.view.editor_area.active_editor_mut().unwrap();
    editor.insert_text("// comment\n");
    assert!(editor.is_dirty());

    // 7. Save active file
    let saved_meta = window.view.editor_area.save_active_file(&fs).unwrap();
    assert_eq!(saved_meta.path, file_path);
    assert!(!window.view.editor_area.active_editor().unwrap().is_dirty());

    // Verify external conflict check
    std::fs::write(&file_path, "externally modified!").unwrap();
    let conflict = fs.check_conflict(&file_path, &saved_meta).unwrap();
    assert!(matches!(conflict, Some(FileConflict::ModifiedOnDisk { .. })));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn test_end_to_end_lsp_and_autocomplete_integration() {
    use rustcode_editor::{CompletionItem, CompletionItemKind};
    use rustcode_ext_host::{LanguageFeatureBridge, ProviderRegistry};
    use rustcode_protocols::lsp::{
        read_framed_message, write_framed_message, InitializeParams, LspClient, LspClientManager,
        LspPosition,
    };
    use std::sync::Arc;
    use tokio::io::duplex;

    // 1. Set up LSP Client with Mock Language Server over duplex
    let (client_read, mut server_write) = duplex(4096);
    let (mut server_read, client_write) = duplex(4096);
    let lsp_client = Arc::new(LspClient::from_io(client_read, client_write));

    tokio::spawn(async move {
        let mut buf = Vec::new();

        // Expect initialize
        let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
        let req: serde_json::Value = serde_json::from_slice(&msg).unwrap();
        assert_eq!(req["method"], "initialize");
        let id = req["id"].as_u64().unwrap();
        let resp = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "capabilities": {
                    "textDocumentSync": 1,
                    "completionProvider": { "triggerCharacters": [".", ":"] }
                }
            }
        });
        write_framed_message(&mut server_write, &serde_json::to_vec(&resp).unwrap()).await.unwrap();

        // Expect initialized
        let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
        let notif: serde_json::Value = serde_json::from_slice(&msg).unwrap();
        assert_eq!(notif["method"], "initialized");

        // Expect didOpen
        let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
        let open: serde_json::Value = serde_json::from_slice(&msg).unwrap();
        assert_eq!(open["method"], "textDocument/didOpen");

        // Expect completion request
        let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
        let comp: serde_json::Value = serde_json::from_slice(&msg).unwrap();
        assert_eq!(comp["method"], "textDocument/completion");
        let comp_id = comp["id"].as_u64().unwrap();
        let comp_resp = json!({
            "jsonrpc": "2.0",
            "id": comp_id,
            "result": [
                {
                    "label": "to_uppercase",
                    "kind": 2,
                    "detail": "fn(&self) -> String",
                    "documentation": "Returns a new uppercase copy of the string.",
                    "insertText": "to_uppercase()"
                }
            ]
        });
        write_framed_message(&mut server_write, &serde_json::to_vec(&comp_resp).unwrap()).await.unwrap();
    });

    let lsp_mgr = Arc::new(LspClientManager::new());
    lsp_client.initialize(InitializeParams::default()).await.unwrap();
    lsp_client.initialized().await.unwrap();
    lsp_mgr.attach_client("rust", lsp_client.clone());

    // 2. Set up LanguageFeatureBridge
    let reg = Arc::new(ProviderRegistry::new());
    let rpc = Arc::new(rustcode_ext_host::RpcBridge::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(reg, rpc, lsp_mgr.clone()));

    // 3. Set up RustCode window and open document
    let app = RustCodeContext::new();
    let mut window = app.create_window();
    let initial_text = "fn main() {\n    let text = \"rust\";\n}\n";
    window.open_file("file:///workspace/main.rs", "main.rs", initial_text, false);

    // Sync didOpen to LSP
    lsp_mgr
        .did_open_document("file:///workspace/main.rs", "rust", 1, initial_text)
        .await
        .unwrap();

    // Query completions from LSP via bridge
    let lsp_items = bridge
        .request_completions(
            "file:///workspace/main.rs",
            "rust",
            LspPosition::new(1, 20),
            Some('.'),
        )
        .await;
    assert_eq!(lsp_items.len(), 1);
    assert_eq!(lsp_items[0].label, "to_uppercase");

    // 4. Attach completion provider to active editor view
    let editor = window.view.editor_area.active_editor_mut().unwrap();
    editor.completion_provider = Some(Arc::new(move |_lang, _pos, _trigger| {
        vec![CompletionItem::new("to_uppercase")
            .with_kind(CompletionItemKind::Method)
            .with_detail("fn(&self) -> String")
            .with_doc("Returns a new uppercase copy of the string.")
            .with_insert_text("to_uppercase()")]
    }));

    // Move cursor right after "text" in `let text = "rust";` (line 1, column 12)
    editor.set_primary_position(rustcode_editor::cursor::Position::new(1, 12));

    let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

    // 5. Type '.' -> Triggers autocomplete
    let dot_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), Modifiers::none()));
    let res = window.dispatch_event(&dot_ev, bounds);
    assert_eq!(res, EventResult::Consumed);

    assert!(window
        .view
        .editor_area
        .active_editor()
        .unwrap()
        .autocomplete
        .is_visible);

    // Type "to_u" to live-filter completion candidates specifically to "to_uppercase"
    for ch in "to_u".chars() {
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
            bounds,
        );
    }

    // 6. Render surface: verify autocomplete popover & documentation preview present in scene graph
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("to_uppercase"));
    assert!(scene.contains_text("fn(&self) -> String"));

    // 7. Commit completion item with Tab key
    let tab_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none()));
    let res = window.dispatch_event(&tab_ev, bounds);
    assert_eq!(res, EventResult::Consumed);

    let editor_mut = window.view.editor_area.active_editor_mut().unwrap();
    assert!(!editor_mut.autocomplete.is_visible);
    assert!(editor_mut.text().contains("let text.to_uppercase() = \"rust\";"));

    // 8. Undo reverts completion
    assert!(editor_mut.undo());
    assert!(editor_mut.text().contains("let text.to_u = \"rust\";"));
}

#[tokio::test]
async fn test_end_to_end_formatting_and_code_actions_integration() {
    use rustcode_app::RustCodeContext;
    use rustcode_ext_host::provider::{ProviderRegistration, ProviderRegistry, ProviderType};
    use rustcode_ext_host::rpc::RpcBridge;
    use rustcode_protocols::lsp::LspClientManager;
    use std::sync::Arc;

    let app = RustCodeContext::new();
    assert!(app.commands.has_command("editor.action.formatDocument"));
    assert!(app.commands.has_command("editor.action.quickFix"));

    let reg = Arc::new(ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp_mgr = Arc::new(LspClientManager::new());

    reg.register(ProviderRegistration {
        id: "rust-fmt".to_string(),
        provider_type: ProviderType::DocumentFormatting,
        language_selector: Some("rust".to_string()),
    });

    reg.register(ProviderRegistration {
        id: "rust-actions".to_string(),
        provider_type: ProviderType::CodeAction,
        language_selector: Some("rust".to_string()),
    });

    let bridge = Arc::new(rustcode_ext_host::LanguageFeatureBridge::new(
        reg,
        rpc.clone(),
        lsp_mgr,
    ));

    let mut window = app.create_window().with_language_bridge(bridge);
    window.open_file(
        "file:///test_e2e.rs",
        "test_e2e.rs",
        "fn main(){\nlet a=1;\nlet b=2;\n}\n",
        false,
    );

    // 1. Formatting
    let rpc_fmt = rpc.clone();
    tokio::spawn(async move {
        rpc_fmt.handle_incoming_response(
            1,
            Some(serde_json::json!([
                {
                    "range": {
                        "start": { "line": 0, "character": 9 },
                        "end": { "line": 0, "character": 10 }
                    },
                    "newText": " {"
                },
                {
                    "range": {
                        "start": { "line": 1, "character": 0 },
                        "end": { "line": 1, "character": 8 }
                    },
                    "newText": "    let a = 1;"
                },
                {
                    "range": {
                        "start": { "line": 2, "character": 0 },
                        "end": { "line": 2, "character": 8 }
                    },
                    "newText": "    let b = 2;"
                }
            ])),
            None,
        );
    });

    assert!(window.format_active_document().await);
    assert_eq!(
        window.view.editor_area.editors.get("file:///test_e2e.rs").unwrap().text(),
        "fn main() {\n    let a = 1;\n    let b = 2;\n}\n"
    );

    // Verify undo restores original
    assert!(window.view.editor_area.editors.get_mut("file:///test_e2e.rs").unwrap().undo());
    assert_eq!(
        window.view.editor_area.editors.get("file:///test_e2e.rs").unwrap().text(),
        "fn main(){\nlet a=1;\nlet b=2;\n}\n"
    );

    // Redo restores formatted
    assert!(window.view.editor_area.editors.get_mut("file:///test_e2e.rs").unwrap().redo());
    assert_eq!(
        window.view.editor_area.editors.get("file:///test_e2e.rs").unwrap().text(),
        "fn main() {\n    let a = 1;\n    let b = 2;\n}\n"
    );

    // 2. Code Action
    let rpc_action = rpc.clone();
    tokio::spawn(async move {
        rpc_action.handle_incoming_response(
            2,
            Some(serde_json::json!([
                {
                    "title": "Rename variable a to val_a",
                    "kind": "quickfix",
                    "edit": {
                        "changes": {
                            "file:///test_e2e.rs": [
                                {
                                    "range": {
                                        "start": { "line": 1, "character": 8 },
                                        "end": { "line": 1, "character": 9 }
                                    },
                                    "newText": "val_a"
                                }
                            ]
                        }
                    }
                }
            ])),
            None,
        );
    });

    assert!(window.show_quick_fixes().await);
    assert!(window.view.is_command_palette_open);
    assert_eq!(window.pending_code_actions.len(), 1);

    assert!(window.apply_code_action_by_index(0));
    assert_eq!(
        window.view.editor_area.editors.get("file:///test_e2e.rs").unwrap().text(),
        "fn main() {\n    let val_a = 1;\n    let b = 2;\n}\n"
    );
}

#[test]
fn test_end_to_end_notebook_editor_kernel_and_save() {
    use rustcode_platform::fs::FileSystemService;
    use rustcode_workbench::{NotebookClickTarget, NotebookDocument};

    let tmp_dir = std::env::temp_dir().join(format!(
        "rustcode_e2e_nb_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let nb_path = tmp_dir.join("e2e_notebook.ipynb");
    let nb_uri = format!("file://{}", nb_path.display());
    let nb_content = r#"{
        "cells": [
            {
                "id": "cell-1",
                "cell_type": "code",
                "execution_count": null,
                "metadata": {},
                "outputs": [],
                "source": ["base = 20\n", "print(\"ok\")"]
            }
        ],
        "metadata": { "language_info": { "name": "python" } },
        "nbformat": 4,
        "nbformat_minor": 5
    }"#;
    std::fs::write(&nb_path, nb_content).unwrap();

    // 1. Bootstrap app and window
    let app = RustCodeContext::new();
    assert!(app
        .commands
        .has_command("workbench.action.files.newUntitledNotebook"));
    assert!(app.commands.has_command("notebook.execute"));
    assert!(app.commands.has_command("notebook.cell.execute"));

    let mut window = app.create_window();
    let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
    let mut surface = MockRenderSurface::new(1024.0, 768.0);

    // 2. Open .ipynb file via window.open_file
    window.open_file(&nb_uri, "e2e_notebook.ipynb", nb_content, false);
    assert!(window.view.editor_area.notebooks.contains_key(&nb_uri));
    assert!(!window.view.editor_area.editors.contains_key(&nb_uri));

    // 3. Render and click [+ Code] button to add a second code cell
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("e2e_notebook.ipynb"));
    assert!(scene.contains_text("base = 20"));

    let add_code_rect = window
        .view
        .editor_area
        .active_notebook()
        .unwrap()
        .hit_targets
        .read()
        .iter()
        .find_map(|(r, t)| match t {
            NotebookClickTarget::AddCode => Some(*r),
            _ => None,
        })
        .unwrap();

    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(add_code_rect.min_x() + 5.0, add_code_rect.min_y() + 5.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert_eq!(
        window
            .view
            .editor_area
            .active_notebook()
            .unwrap()
            .document
            .cells
            .len(),
        2
    );

    // Type `base + 22` into the newly added cell and run all via [Run All]
    for (k, txt) in [
        (KeyCode::Char('b'), Some("b")),
        (KeyCode::Char('a'), Some("a")),
        (KeyCode::Char('s'), Some("s")),
        (KeyCode::Char('e'), Some("e")),
        (KeyCode::Space, None),
        (KeyCode::Char('+'), Some("+")),
        (KeyCode::Space, None),
        (KeyCode::Char('2'), Some("2")),
        (KeyCode::Char('2'), Some("2")),
    ] {
        let mut ev = KeyEvent::new(k, Modifiers::none());
        ev.text = txt.map(|s| s.to_string());
        window.dispatch_event(&InputEvent::KeyDown(ev), bounds);
    }

    let run_all_rect = window
        .view
        .editor_area
        .active_notebook()
        .unwrap()
        .hit_targets
        .read()
        .iter()
        .find_map(|(r, t)| match t {
            NotebookClickTarget::RunAll => Some(*r),
            _ => None,
        })
        .unwrap();

    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(run_all_rect.min_x() + 5.0, run_all_rect.min_y() + 5.0),
            MouseButton::Left,
        )),
        bounds,
    );

    let scene2 = window.render(&mut surface);
    assert!(scene2.contains_text("e2e_notebook.ipynb"));
    assert!(scene2.contains_text("\u{ea71}"), "unsaved dot (codicon circle-filled)");
    assert!(scene2.contains_text("ok"));
    assert!(scene2.contains_text("42"));

    // 4. Save active notebook and reload from disk to verify persistence
    let fs = FileSystemService::new();
    window.view.editor_area.save_active_file(&fs).unwrap();
    assert!(
        !window
            .view
            .editor_area
            .active_notebook()
            .unwrap()
            .document
            .is_dirty
    );

    let reloaded_raw = std::fs::read_to_string(&nb_path).unwrap();
    let reloaded = NotebookDocument::from_ipynb_json(&nb_uri, &reloaded_raw).unwrap();
    assert_eq!(reloaded.cells.len(), 2);
    assert_eq!(reloaded.cells[0].outputs[0].plain_text(), "ok\n");
    assert_eq!(reloaded.cells[1].execution_count, Some(2));
    assert_eq!(reloaded.cells[1].outputs[0].plain_text(), "42");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_end_to_end_breadcrumbs_minimap_and_settings_live_toggles() {
    use rustcode_editor::Position;
    use rustcode_platform::render::MouseMoveEvent;
    use rustcode_workbench::{SettingsHitTarget, Workspace};

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    window.view.workspace = Workspace::from_folder(PathBuf::from("/workspace"));

    let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let font = FontMetrics::default_monospace();

    let mut src = String::from(
        "pub struct Engine {\n    pub state: usize,\n}\n\nimpl Engine {\n    pub fn tick(&mut self) {\n        let v = 1;\n    }\n}\n",
    );
    for i in 0..160 {
        src.push_str(&format!("// extra line {}\n", i));
    }

    window.open_file("file:///workspace/src/lib.rs", "lib.rs", &src, false);
    window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(Position::new(6, 12));
    window.sync_configuration();

    let scene = window.render(&mut surface);
    assert!(scene.contains_text("workspace"));
    assert!(scene.contains_text("src"));
    assert!(scene.contains_text("lib.rs"));
    assert!(scene.contains_text("Engine"));
    assert!(scene.contains_text("tick"));

    let regions = window.view.compute_regions(bounds);
    let bc_rect = window
        .view
        .editor_area
        .breadcrumbs_rect(regions.editor_area)
        .unwrap();
    let content_rect = window
        .view
        .editor_area
        .content_rect(regions.editor_area);
    let mm_rect = window
        .view
        .editor_area
        .active_editor()
        .unwrap()
        .minimap_rect(content_rect)
        .unwrap();
    assert!(
        scene.quads().iter().any(|q| q.bounds.min_x() >= mm_rect.min_x() - 0.1),
        "Expected minimap quads in rendered scene"
    );

    // Click `Engine` symbol breadcrumb -> jumps cursor to line 0
    let item_rects = window
        .view
        .editor_area
        .breadcrumbs
        .compute_item_rects(bc_rect, &font);
    let (_, engine_rect) = item_rects
        .into_iter()
        .find(|(idx, _)| window.view.editor_area.breadcrumbs.items[*idx].label == "Engine")
        .unwrap();
    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(engine_rect.min_x() + 4.0, engine_rect.min_y() + 10.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert_eq!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .primary_position()
            .line,
        0
    );
    // M5.1/M5.2: clicking a breadcrumb segment also opens its sibling picker overlay;
    // dismiss it with Escape before interacting with the editor minimap underneath.
    assert!(window.view.editor_area.is_breadcrumb_picker_open());
    assert_eq!(
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        ),
        EventResult::Consumed
    );
    assert!(!window.view.editor_area.is_breadcrumb_picker_open());

    // Click & drag minimap, then release outside editor_area
    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(mm_rect.min_x() + 20.0, mm_rect.max_y() - 30.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .minimap_dragging
    );
    assert!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .scroll_top
            > 20.0
    );
    window.dispatch_event(
        &InputEvent::MouseMove(MouseMoveEvent {
            position: Point::new(mm_rect.min_x() + 20.0, mm_rect.min_y() + 40.0),
        }),
        bounds,
    );
    window.dispatch_event(
        &InputEvent::MouseUp(MouseEvent::new(
            Point::new(50.0, 50.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert!(
        !window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .minimap_dragging
    );

    // Press Ctrl+, to open Settings UI and toggle editor.minimap.enabled and breadcrumbs.enabled
    let ctrl_comma = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char(','),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    assert_eq!(window.dispatch_event(&ctrl_comma, bounds), EventResult::Consumed);
    assert_eq!(
        window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri,
        "rustcode://settings"
    );

    window.render(&mut surface);
    let search_rect = window
        .view
        .editor_area
        .settings_views
        .get("rustcode://settings")
        .unwrap()
        .hit_targets
        .read()
        .iter()
        .find_map(|t| match t {
            SettingsHitTarget::SearchBar(r) => Some(*r),
            _ => None,
        })
        .unwrap();
    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(search_rect.min_x() + 6.0, search_rect.min_y() + 6.0),
            MouseButton::Left,
        )),
        bounds,
    );
    for ch in "minimap".chars() {
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
            bounds,
        );
    }
    window.render(&mut surface);
    let minimap_toggle = window
        .view
        .editor_area
        .settings_views
        .get("rustcode://settings")
        .unwrap()
        .hit_targets
        .read()
        .iter()
        .find_map(|t| match t {
            SettingsHitTarget::ToggleBool { key, rect } if key == "editor.minimap.enabled" => {
                Some(*rect)
            }
            _ => None,
        })
        .unwrap();
    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(minimap_toggle.min_x() + 5.0, minimap_toggle.min_y() + 5.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert_eq!(
        app.config.get::<bool>("editor.minimap.enabled"),
        Some(false)
    );
    assert!(!window.view.editor_area.minimap_enabled);

    // Search for "breadcrumbs" and toggle breadcrumbs.enabled -> false
    {
        let settings_view = window
            .view
            .editor_area
            .settings_views
            .get_mut("rustcode://settings")
            .unwrap();
        settings_view.state.apply_search("breadcrumbs");
        settings_view.scroll_top = 0.0;
    }
    window.render(&mut surface);
    let bc_toggle = window
        .view
        .editor_area
        .settings_views
        .get("rustcode://settings")
        .unwrap()
        .hit_targets
        .read()
        .iter()
        .find_map(|t| match t {
            SettingsHitTarget::ToggleBool { key, rect } if key == "breadcrumbs.enabled" => {
                Some(*rect)
            }
            _ => None,
        })
        .unwrap();
    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(bc_toggle.min_x() + 5.0, bc_toggle.min_y() + 5.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert_eq!(app.config.get::<bool>("breadcrumbs.enabled"), Some(false));
    assert!(!window.view.editor_area.breadcrumbs_enabled);

    // Switch back to lib.rs tab and verify content_rect & minimap_rect reflect disabled toggles
    window.dispatch_event(
        &InputEvent::MouseDown(MouseEvent::new(
            Point::new(regions.editor_area.min_x() + 20.0, regions.editor_area.min_y() + 15.0),
            MouseButton::Left,
        )),
        bounds,
    );
    assert_eq!(
        window
            .view
            .editor_area
            .content_rect(regions.editor_area)
            .min_y(),
        regions.editor_area.min_y() + 35.0
    );
    assert!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .minimap_rect(window.view.editor_area.content_rect(regions.editor_area))
            .is_none()
    );
    let scene_after = window.render(&mut surface);
    assert!(!scene_after.contains_text("Engine > tick"));
}

#[test]
fn test_end_to_end_notebook_breadcrumbs_and_accessibility() {
    use rustcode_platform::accessibility::AccessibleRole;
    use rustcode_workbench::Workspace;

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    window.view.workspace = Workspace::from_folder(PathBuf::from("/workspace"));

    let ipynb_json = r#"{
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {},
        "cells": [
            {
                "cell_type": "code",
                "metadata": {},
                "execution_count": null,
                "source": ["x = 10 + 5"],
                "outputs": []
            }
        ]
    }"#;
    window.open_file(
        "file:///workspace/notebooks/demo.ipynb",
        "demo.ipynb",
        ipynb_json,
        false,
    );

    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("notebooks"));
    assert!(scene.contains_text("demo.ipynb"));

    let tree = window.accessibility_tree(Rect::from_xywh(0.0, 0.0, 1024.0, 768.0));
    assert!(
        tree.find_by_role(AccessibleRole::Tab)
            .iter()
            .any(|n| n.state.selected && n.name == "demo.ipynb")
    );
    let bc_labels: Vec<&str> = tree
        .find_by_role(AccessibleRole::BreadcrumbItem)
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(bc_labels, vec!["workspace", "notebooks", "demo.ipynb"]);
    assert!(tree.find_by_id("notebook.cells").is_some());
    assert!(!tree.find_by_role(AccessibleRole::StatusBar).is_empty());
}

#[test]
fn test_e2e_multi_cursor_ctrl_d_ctrl_alt_arrows_and_escape() {
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point, Rect,
    };

    let app = RustCodeContext::new();
    assert!(app.commands.has_command("editor.action.addSelectionToNextFindMatch"));
    assert!(app.commands.has_command("editor.action.insertCursorAbove"));
    assert!(app.commands.has_command("editor.action.insertCursorBelow"));

    let mut window = app.create_window();
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

    window.open_file(
        "file:///workspace/multi.rs",
        "multi.rs",
        "let item = 1;\nlet item = 2;\nlet item = 3;\n",
        false,
    );
    let _ = window.render(&mut surface);

    // Click on "item" on line 0 to ensure Editor focus and editorTextFocus context
    let font = FontMetrics::default_monospace();
    let regions = window.view.compute_regions(bounds);
    let content_rect = window.view.editor_area.content_rect(regions.editor_area);
    let gutter_w = window
        .view
        .editor_area
        .active_editor()
        .unwrap()
        .gutter_width(&font);
    let click = InputEvent::MouseDown(MouseEvent::new(
        Point::new(
            content_rect.min_x() + gutter_w + 8.0 + 5.0 * font.char_width,
            content_rect.min_y() + 0.5 * font.line_height,
        ),
        MouseButton::Left,
    ));
    assert_eq!(window.dispatch_event(&click, bounds), EventResult::Consumed);

    // Ctrl+D x3 via KeybindingService -> selects all three "item" occurrences
    let ctrl_d = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('d'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    assert_eq!(window.dispatch_event(&ctrl_d, bounds), EventResult::Consumed);
    assert_eq!(window.dispatch_event(&ctrl_d, bounds), EventResult::Consumed);
    assert_eq!(window.dispatch_event(&ctrl_d, bounds), EventResult::Consumed);
    assert_eq!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .selections
            .len(),
        3
    );

    // Type "val" to replace all three simultaneously
    for ch in ['v', 'a', 'l'] {
        let ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()));
        assert_eq!(window.dispatch_event(&ev, bounds), EventResult::Consumed);
    }
    assert_eq!(
        window.view.editor_area.active_editor().unwrap().text(),
        "let val = 1;\nlet val = 2;\nlet val = 3;\n"
    );

    // Escape collapses secondary cursors
    let esc = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
    assert_eq!(window.dispatch_event(&esc, bounds), EventResult::Consumed);
    assert_eq!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .selections
            .len(),
        1
    );

    // Ctrl+Alt+Up from line 2 adds cursors upward
    window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(rustcode_editor::Position::new(2, 4));
    let ctrl_alt_up = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::ArrowUp,
        Modifiers {
            ctrl: true,
            shift: false,
            alt: true,
            meta: false,
        },
    ));
    assert_eq!(
        window.dispatch_event(&ctrl_alt_up, bounds),
        EventResult::Consumed
    );
    assert_eq!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .selections
            .len(),
        2
    );
}

#[test]
fn test_e2e_code_folding_gutter_and_keybinding_chords() {
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point, Rect,
    };

    let app = RustCodeContext::new();
    assert!(app.commands.has_command("editor.fold"));
    assert!(app.commands.has_command("editor.unfold"));
    assert!(app.commands.has_command("editor.foldAll"));
    assert!(app.commands.has_command("editor.unfoldAll"));

    let mut window = app.create_window();
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

    window.open_file(
        "file:///workspace/fold.rs",
        "fold.rs",
        "fn first() {\n    let hidden_one = 1;\n}\nfn second() {\n    let hidden_two = 2;\n}\n",
        false,
    );
    let scene_open = window.render(&mut surface);
    assert!(scene_open.contains_text("hidden_one"));
    assert!(scene_open.contains_text("hidden_two"));

    // Click fold chevron on line 0
    let font = FontMetrics::default_monospace();
    let regions = window.view.compute_regions(bounds);
    let content_rect = window.view.editor_area.content_rect(regions.editor_area);
    let gutter_w = window
        .view
        .editor_area
        .active_editor()
        .unwrap()
        .gutter_width(&font);
    let fold_click = InputEvent::MouseDown(MouseEvent::new(
        Point::new(
            content_rect.min_x() + gutter_w - 8.0,
            content_rect.min_y() + 0.5 * font.line_height,
        ),
        MouseButton::Left,
    ));
    assert_eq!(
        window.dispatch_event(&fold_click, bounds),
        EventResult::Consumed
    );
    let scene_folded = window.render(&mut surface);
    assert!(!scene_folded.contains_text("hidden_one"));
    assert!(scene_folded.contains_text(" ..."));
    assert!(scene_folded.contains_text("hidden_two"));

    // Chord Ctrl+K Ctrl+0 folds all
    let ctrl_k = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('k'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    let ctrl_0 = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('0'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(window.dispatch_event(&ctrl_0, bounds), EventResult::Consumed);
    let scene_all_folded = window.render(&mut surface);
    assert!(!scene_all_folded.contains_text("hidden_one"));
    assert!(!scene_all_folded.contains_text("hidden_two"));

    // Chord Ctrl+K Ctrl+J unfolds all
    let ctrl_j = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('j'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(window.dispatch_event(&ctrl_j, bounds), EventResult::Consumed);
    let scene_unfolded = window.render(&mut surface);
    assert!(scene_unfolded.contains_text("hidden_one"));
    assert!(scene_unfolded.contains_text("hidden_two"));
}

#[test]
fn test_e2e_word_wrap_config_sync_and_scene_rendering() {
    use rustcode_platform::configuration::ConfigurationTarget;
    use rustcode_platform::render::{MockRenderSurface, Rect};
    use rustcode_workbench::settings_ui::default_settings_schema;
    use serde_json::json;

    // Verify Settings UI schema exposes both editor.wordWrap and editor.wordWrapColumn
    let schema = default_settings_schema();
    assert!(schema.iter().any(|s| s.key == "editor.wordWrap"));
    assert!(schema.iter().any(|s| s.key == "editor.wordWrapColumn"));

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

    window.open_file(
        "file:///workspace/wrap.txt",
        "wrap.txt",
        "firstword secondword thirdword fourthword\nnextline",
        false,
    );

    app.config
        .update("editor.wordWrap", json!("wordWrapColumn"), ConfigurationTarget::User)
        .unwrap();
    app.config
        .update("editor.wordWrapColumn", json!(18), ConfigurationTarget::User)
        .unwrap();
    window.sync_configuration();

    let ed = window.view.editor_area.active_editor().unwrap();
    assert_eq!(ed.word_wrap, rustcode_editor::WordWrapMode::WordWrapColumn);
    assert_eq!(ed.word_wrap_column, 18);

    let scene = window.render(&mut surface);
    let font = FontMetrics::default_monospace();
    let regions = window.view.compute_regions(bounds);
    let content_rect = window.view.editor_area.content_rect(regions.editor_area);
    let gutter_w = window
        .view
        .editor_area
        .active_editor()
        .unwrap()
        .gutter_width(&font);

    // "nextline" must render below visual row 1 because line 0 wrapped across multiple rows
    let next_run = scene
        .glyph_runs()
        .into_iter()
        .find(|g| g.text == "nextline" && g.origin.x >= content_rect.min_x() + gutter_w)
        .expect("nextline must render in editor scene");
    assert!(next_run.origin.y >= content_rect.min_y() + font.line_height * 2.0);
}

#[test]
fn test_e2e_split_editor_grid_side_by_side_stacked_focus_and_close() {
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point, Rect,
    };

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    let mut surface = MockRenderSurface::new(1200.0, 800.0);
    let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

    window.open_file("file:///workspace/a.rs", "a.rs", "fn alpha() {}\n", false);
    window.open_file(
        "file:///workspace/b.rs",
        "b.rs",
        "fn beta_one() {}\nfn beta_two() {}\n",
        false,
    );

    // 1. Ctrl+\ splits active editor horizontally (side-by-side)
    let ctrl_backslash = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('\\'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    assert_eq!(
        window.dispatch_event(&ctrl_backslash, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.groups.len(), 2);
    let gid1 = window.view.editor_area.model.active_group_id();
    assert_ne!(gid1, 0);

    let regions = window.view.compute_regions(bounds);
    let rects = window
        .view
        .editor_area
        .model
        .compute_group_rects(regions.editor_area);
    assert_eq!(rects.len(), 2);
    assert!(rects[1].1.min_x() > rects[0].1.max_x());

    // 2. Shared TextDocument across group 0 and group 1 with isolated cursor & scroll
    window
        .view
        .editor_area
        .editor_for_group_mut(0, "file:///workspace/b.rs")
        .unwrap()
        .scroll_top = 1.0;
    window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .set_primary_position(rustcode_editor::Position::new(1, 0));

    let type_z = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('/'), Modifiers::none()));
    assert_eq!(window.dispatch_event(&type_z, bounds), EventResult::Consumed);

    assert_eq!(
        window
            .view
            .editor_area
            .editor_for_group(0, "file:///workspace/b.rs")
            .unwrap()
            .text(),
        window
            .view
            .editor_area
            .editor_for_group(gid1, "file:///workspace/b.rs")
            .unwrap()
            .text()
    );
    assert_eq!(
        window
            .view
            .editor_area
            .editor_for_group(0, "file:///workspace/b.rs")
            .unwrap()
            .primary_position()
            .line,
        0
    );
    assert_eq!(
        window
            .view
            .editor_area
            .editor_for_group(0, "file:///workspace/b.rs")
            .unwrap()
            .scroll_top,
        1.0
    );
    assert_eq!(
        window
            .view
            .editor_area
            .editor_for_group(gid1, "file:///workspace/b.rs")
            .unwrap()
            .scroll_top,
        0.0
    );

    // 3. Ctrl+K Ctrl+\ creates a vertical (stacked) split -> 3 groups
    let ctrl_k = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('k'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_backslash, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.groups.len(), 3);
    let gid2 = window.view.editor_area.model.active_group_id();
    let rects3 = window
        .view
        .editor_area
        .model
        .compute_group_rects(regions.editor_area);
    let r1 = rects3.iter().find(|(id, _)| *id == gid1).unwrap().1;
    let r2 = rects3.iter().find(|(id, _)| *id == gid2).unwrap().1;
    assert!(r2.min_y() > r1.max_y());

    // Render multi-group scene cleanly
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("b.rs"));

    // 4. Spatial focus switching via Ctrl+1, Ctrl+2, Ctrl+K Ctrl+Arrow{Left,Right,Up,Down}, and
    //    mouse click. Layout is `[0 | (gid1 / gid2)]` (gid2 is stacked below gid1).
    let ctrl_1 = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('1'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    assert_eq!(window.dispatch_event(&ctrl_1, bounds), EventResult::Consumed);
    assert_eq!(window.view.editor_area.model.active_group_id(), 0);

    let ctrl_2 = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('2'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    assert_eq!(window.dispatch_event(&ctrl_2, bounds), EventResult::Consumed);
    assert_eq!(window.view.editor_area.model.active_group_id(), gid1);

    let ctrl_mod = Modifiers {
        ctrl: true,
        shift: false,
        alt: false,
        meta: false,
    };
    let ctrl_right = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, ctrl_mod));
    let ctrl_left = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, ctrl_mod));
    let ctrl_down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, ctrl_mod));
    let ctrl_up = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, ctrl_mod));

    // Nothing sits to the right of gid1, so Ctrl+K Ctrl+Right stays on gid1.
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_right, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.active_group_id(), gid1);

    // gid2 is stacked directly below gid1.
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_down, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.active_group_id(), gid2);

    // Ctrl+K Ctrl+Up returns to gid1 above gid2.
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_up, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.active_group_id(), gid1);

    // Ctrl+K Ctrl+Left moves to group 0; Ctrl+K Ctrl+Right returns to top-most gid1.
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_left, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.active_group_id(), 0);

    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_right, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.active_group_id(), gid1);

    // Click inside group 0 switches focus back to 0
    let r0 = rects3.iter().find(|(id, _)| *id == 0).unwrap().1;
    let click_g0 = InputEvent::MouseDown(MouseEvent::new(
        Point::new(r0.min_x() + 50.0, r0.min_y() + 80.0),
        MouseButton::Left,
    ));
    assert_eq!(window.dispatch_event(&click_g0, bounds), EventResult::Consumed);
    assert_eq!(window.view.editor_area.model.active_group_id(), 0);

    // Accessibility tree exposes all groups and only marks active group focused
    let tree = window.accessibility_tree(bounds);
    assert!(tree.find_by_id("workbench.editorGroup.0").is_some());
    assert!(tree
        .find_by_id(&format!("workbench.editorGroup.{}", gid1))
        .is_some());
    assert!(tree
        .find_by_id(&format!("workbench.editorGroup.{}", gid2))
        .is_some());
    assert!(tree
        .find_by_id("workbench.editorGroup.0")
        .unwrap()
        .children
        .iter()
        .any(|c| c.state.focused));
    assert!(!tree
        .find_by_id(&format!("workbench.editorGroup.{}", gid1))
        .unwrap()
        .children
        .iter()
        .any(|c| c.state.focused));

    // 5. Focus group 2 (below gid1) and close via Ctrl+K W (workbench.action.closeEditorsInGroup)
    assert_eq!(window.dispatch_event(&ctrl_2, bounds), EventResult::Consumed);
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(
        window.dispatch_event(&ctrl_down, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.active_group_id(), gid2);

    let plain_w = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('w'), Modifiers::none()));
    window.dispatch_event(&ctrl_k, bounds);
    assert_eq!(window.dispatch_event(&plain_w, bounds), EventResult::Consumed);
    assert_eq!(window.view.editor_area.model.groups.len(), 2);
}

#[test]
fn test_e2e_custom_editor_in_split_pane_with_phase6_features() {
    use rustcode_ext_host::manifest::{CustomEditorContribution, CustomEditorSelector};
    use rustcode_ext_host::provider::ProviderRegistry;
    use rustcode_ext_host::rpc::RpcBridge;
    use rustcode_ext_host::webview::WebviewOptions;
    use rustcode_ext_host::LanguageFeatureBridge;
    use rustcode_platform::configuration::ConfigurationTarget;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point, Rect,
    };
    use rustcode_protocols::lsp::LspClientManager;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let app = RustCodeContext::new();
    app.config
        .update("editor.wordWrap", json!("on"), ConfigurationTarget::User)
        .unwrap();

    let registry = Arc::new(ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));
    bridge.custom_editor_manager.register_provider(
        "custom.hexViewer",
        WebviewOptions {
            enable_scripts: true,
            local_resource_roots: vec![],
        },
        true,
    );

    let mut window = app.create_window().with_language_bridge(bridge.clone());
    window.register_custom_editor_contribution(CustomEditorContribution {
        view_type: "custom.hexViewer".to_string(),
        display_name: "Hex Viewer".to_string(),
        selector: vec![CustomEditorSelector {
            filename_pattern: "*.bin".to_string(),
            ..Default::default()
        }],
        priority: Some("default".to_string()),
    });

    let mut surface = MockRenderSurface::new(1200.0, 800.0);
    let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

    // Group 0: regular .rs file with M3 folding & word-wrap
    window.open_file(
        "file:///workspace/main.rs",
        "main.rs",
        "fn folded_fn() {\n    let inside = 42;\n}\n",
        false,
    );
    window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .fold_at_cursor();

    // Split editor horizontally -> Group 1
    let ctrl_backslash = InputEvent::KeyDown(KeyEvent::new(
        KeyCode::Char('\\'),
        Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        },
    ));
    assert_eq!(
        window.dispatch_event(&ctrl_backslash, bounds),
        EventResult::Consumed
    );
    assert_eq!(window.view.editor_area.model.groups.len(), 2);

    // Open .bin custom editor in Group 1
    let bin_uri = "file:///workspace/firmware.bin";
    window.open_file(bin_uri, "firmware.bin", "\x00\x01", false);
    let session = bridge
        .custom_editor_manager
        .find_session_by_uri(bin_uri, Some("custom.hexViewer"))
        .unwrap();

    let clicks_received = Arc::new(AtomicUsize::new(0));
    let clicks_clone = clicks_received.clone();
    bridge
        .webview_manager
        .on_did_receive_message(&session.panel_id, move |msg| {
            if msg["command"] == "click" && msg["text"] == "Inspect Hex" {
                clicks_clone.fetch_add(1, Ordering::SeqCst);
            }
        });
    bridge.webview_manager.set_html(
        &session.panel_id,
        "<h1>Hex Dump</h1><p>0000: 7f 45 4c 46</p><button>Inspect Hex</button>",
    );
    window.sync_webviews();

    // Render concurrently in split grid
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("folded_fn"));
    assert!(scene.contains_text("Hex Dump"));
    assert!(scene.contains_text("0000: 7f 45 4c 46"));
    assert!(scene.contains_text("Inspect Hex"));

    // Click button inside split custom editor pane -> delivers outbound message to ExtHostWebviewManager
    let btn_rect = window
        .view
        .editor_area
        .webviews
        .get(bin_uri)
        .unwrap()
        .button_targets
        .read()[0]
        .0;
    let click_btn = InputEvent::MouseDown(MouseEvent::new(
        Point::new(btn_rect.min_x() + 6.0, btn_rect.min_y() + 6.0),
        MouseButton::Left,
    ));
    assert_eq!(
        window.dispatch_event(&click_btn, bounds),
        EventResult::Consumed
    );
    assert_eq!(clicks_received.load(Ordering::SeqCst), 1);

    let tree = window.accessibility_tree(bounds);
    assert!(tree.find_by_id("workbench.editor.text.file:///workspace/main.rs").is_some());
    assert!(tree
        .find_by_id("workbench.editor.webview.file:///workspace/firmware.bin")
        .is_some());
}

