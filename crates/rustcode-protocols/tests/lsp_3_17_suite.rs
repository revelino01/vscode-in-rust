//! Comprehensive M6.1 integration tests for Spec-Compliant LSP 3.17 & Core Built-in Languages.

use parking_lot::Mutex;
use rustcode_protocols::codec::{read_framed_message, write_framed_message};
use rustcode_protocols::lsp::*;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{duplex, AsyncWriteExt};

#[tokio::test]
async fn test_server_to_client_request_id_collision_and_all_handlers() {
    let (client_read, mut server_write) = duplex(64 * 1024);
    let (mut server_read, client_write) = duplex(64 * 1024);

    let client = LspClient::from_io(client_read, client_write);

    // Configure handlers on client
    client.set_configuration_section("rust-analyzer", json!({ "checkOnSave": true }));
    client.on_apply_edit(|params| ApplyWorkspaceEditResponse {
        applied: params.label.as_deref() == Some("Rename foo"),
        failure_reason: None,
        failed_change: None,
    });
    client.on_show_message_request(|params| {
        params
            .actions
            .as_ref()
            .and_then(|acts| acts.first().cloned())
    });

    let refreshes = Arc::new(Mutex::new(Vec::<LspRefreshKind>::new()));
    let refreshes_cb = refreshes.clone();
    client.on_refresh(move |kind| {
        refreshes_cb.lock().push(kind);
    });

    let shown_msgs = Arc::new(Mutex::new(Vec::<String>::new()));
    let shown_cb = shown_msgs.clone();
    client.on_show_message(move |m| {
        shown_cb.lock().push(m.message.clone());
    });

    let server_task = tokio::spawn(async move {
        let mut buf = Vec::new();

        // 1. Read client's outgoing request (id = 1, textDocument/hover), DO NOT respond yet!
        let raw_hover = read_framed_message(&mut server_read, &mut buf)
            .await
            .unwrap()
            .unwrap();
        let hover_req: Value = serde_json::from_slice(&raw_hover).unwrap();
        assert_eq!(hover_req["method"], "textDocument/hover");
        let client_hover_id = hover_req["id"].as_u64().unwrap();
        assert_eq!(client_hover_id, 1);

        // 2. While client request id=1 is STILL pending, send Server->Client requests using
        //    COLLIDING integer id=1 AND string IDs!
        let server_requests = vec![
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "workspace/configuration",
                "params": {
                    "items": [
                        { "section": "rust-analyzer" },
                        { "section": "missing-section" }
                    ]
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": "reg-cap-1",
                "method": "client/registerCapability",
                "params": {
                    "registrations": [
                        { "id": "watch-rs", "method": "workspace/didChangeWatchedFiles", "registerOptions": { "watchers": [] } }
                    ]
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "window/workDoneProgress/create",
                "params": { "token": "ra-indexing" }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": "apply-1",
                "method": "workspace/applyEdit",
                "params": {
                    "label": "Rename foo",
                    "edit": { "changes": {} }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": "show-msg-1",
                "method": "window/showMessageRequest",
                "params": {
                    "type": 2,
                    "message": "Reload workspace?",
                    "actions": [{ "title": "Reload" }, { "title": "Later" }]
                }
            }),
            json!({ "jsonrpc": "2.0", "id": 10, "method": "workspace/semanticTokens/refresh", "params": null }),
            json!({ "jsonrpc": "2.0", "id": 11, "method": "workspace/inlayHint/refresh", "params": null }),
            json!({ "jsonrpc": "2.0", "id": 12, "method": "workspace/codeLens/refresh", "params": null }),
            json!({ "jsonrpc": "2.0", "id": 13, "method": "workspace/diagnostic/refresh", "params": null }),
            json!({ "jsonrpc": "2.0", "id": 14, "method": "workspace/foldingRange/refresh", "params": null }),
            json!({ "jsonrpc": "2.0", "id": "unknown-1", "method": "custom/unsupported", "params": null }),
        ];

        for req in &server_requests {
            write_framed_message(&mut server_write, &serde_json::to_vec(req).unwrap())
                .await
                .unwrap();
        }

        // Collect all 11 responses from the client (may arrive concurrently in any order)
        let mut responses = std::collections::HashMap::<String, Value>::new();
        for _ in 0..server_requests.len() {
            let raw = read_framed_message(&mut server_read, &mut buf)
                .await
                .unwrap()
                .unwrap();
            let v: Value = serde_json::from_slice(&raw).unwrap();
            responses.insert(v["id"].to_string(), v);
        }

        // Verify workspace/configuration response with colliding integer id=1
        assert_eq!(
            responses["1"]["result"],
            json!([{ "checkOnSave": true }, null])
        );
        // Verify registerCapability string id response
        assert_eq!(responses["\"reg-cap-1\""]["result"], Value::Null);
        // Verify workDoneProgress/create response
        assert_eq!(responses["2"]["result"], Value::Null);
        // Verify workspace/applyEdit response
        assert_eq!(responses["\"apply-1\""]["result"]["applied"], json!(true));
        // Verify window/showMessageRequest selected action
        assert_eq!(
            responses["\"show-msg-1\""]["result"],
            json!({ "title": "Reload" })
        );
        // Verify all 5 refresh responses
        for rid in ["10", "11", "12", "13", "14"] {
            assert_eq!(responses[rid]["result"], Value::Null);
        }
        // Verify unknown method returned JSON-RPC -32601 MethodNotFound
        assert_eq!(
            responses["\"unknown-1\""]["error"]["code"],
            json!(JsonRpcError::METHOD_NOT_FOUND)
        );

        // Unregister capability
        let unreg = json!({
            "jsonrpc": "2.0",
            "id": "unreg-1",
            "method": "client/unregisterCapability",
            "params": {
                "unregisterations": [
                    { "id": "watch-rs", "method": "workspace/didChangeWatchedFiles" }
                ]
            }
        });
        write_framed_message(&mut server_write, &serde_json::to_vec(&unreg).unwrap())
            .await
            .unwrap();
        let raw_unreg = read_framed_message(&mut server_read, &mut buf)
            .await
            .unwrap()
            .unwrap();
        let unreg_resp: Value = serde_json::from_slice(&raw_unreg).unwrap();
        assert_eq!(unreg_resp["id"], "unreg-1");
        assert_eq!(unreg_resp["result"], Value::Null);

        // 3. FINALLY answer client's original hover request id=1!
        let hover_resp = json!({
            "jsonrpc": "2.0",
            "id": client_hover_id,
            "result": {
                "contents": { "kind": "markdown", "value": "fn intact()" }
            }
        });
        write_framed_message(&mut server_write, &serde_json::to_vec(&hover_resp).unwrap())
            .await
            .unwrap();
    });

    let hover = client
        .hover("file:///test.rs", LspPosition::new(0, 0))
        .await
        .unwrap()
        .expect("original hover request must survive colliding server request id=1");
    assert_eq!(hover.contents.value, "fn intact()");

    server_task.await.unwrap();

    // Verify all 5 refresh events were emitted and capability was unregistered
    let r = refreshes.lock();
    assert_eq!(r.len(), 5);
    assert!(r.contains(&LspRefreshKind::SemanticTokens));
    assert!(r.contains(&LspRefreshKind::InlayHint));
    assert!(r.contains(&LspRefreshKind::CodeLens));
    assert!(r.contains(&LspRefreshKind::Diagnostic));
    assert!(r.contains(&LspRefreshKind::FoldingRange));
    assert!(client.registered_capabilities().is_empty());
    assert!(shown_msgs.lock().contains(&"Reload workspace?".to_string()));
}

#[test]
fn test_location_link_full_serde_and_integer_code_action_trigger_kind() {
    // Full LocationLink with BOTH targetRange and targetSelectionRange + originSelectionRange
    let link_array_json = r#"[{
        "originSelectionRange": {
            "start": { "line": 3, "character": 8 },
            "end": { "line": 3, "character": 12 }
        },
        "targetUri": "file:///src/lib.rs",
        "targetRange": {
            "start": { "line": 20, "character": 0 },
            "end": { "line": 35, "character": 1 }
        },
        "targetSelectionRange": {
            "start": { "line": 20, "character": 7 },
            "end": { "line": 20, "character": 11 }
        }
    }]"#;

    let resp: GotoDefinitionResponse = serde_json::from_str(link_array_json).unwrap();
    let links = resp.clone().into_location_links();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target_uri, "file:///src/lib.rs");
    assert_eq!(links[0].target_range.end.line, 35);
    assert_eq!(links[0].target_selection_range.start.character, 7);
    assert_eq!(links[0].origin_selection_range.unwrap().start.line, 3);

    let locs = resp.into_locations();
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].uri, "file:///src/lib.rs");
    assert_eq!(locs[0].range.start.character, 7);

    // Direct LspLocation deserialization of a full LocationLink MUST NOT fail with duplicate field!
    let direct_locs: Vec<LspLocation> = serde_json::from_str(link_array_json).unwrap();
    assert_eq!(direct_locs.len(), 1);
    assert_eq!(direct_locs[0].range.start.character, 7);

    // CodeActionTriggerKind MUST serialize as JSON integers 1 and 2 per LSP 3.17
    assert_eq!(
        serde_json::to_value(CodeActionTriggerKind::Invoked).unwrap(),
        json!(1)
    );
    assert_eq!(
        serde_json::to_value(CodeActionTriggerKind::Automatic).unwrap(),
        json!(2)
    );
    let ctx = CodeActionContext::new(Vec::new());
    let ctx_val = serde_json::to_value(&ctx).unwrap();
    assert_eq!(ctx_val["triggerKind"], json!(1));
    let roundtrip: CodeActionContext = serde_json::from_value(ctx_val).unwrap();
    assert_eq!(roundtrip.trigger_kind, Some(CodeActionTriggerKind::Invoked));
}

#[tokio::test]
async fn test_lsp_3_17_full_requests_notifications_incremental_sync_and_notebooks() {
    let (client_read, mut server_write) = duplex(64 * 1024);
    let (mut server_read, client_write) = duplex(64 * 1024);
    let client = LspClient::from_io(client_read, client_write);

    let progress_events = Arc::new(Mutex::new(Vec::<ProgressParams>::new()));
    let prog_cb = progress_events.clone();
    client.on_progress(move |p| prog_cb.lock().push(p.clone()));

    let log_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_cb = log_events.clone();
    client.on_log_message(move |l| log_cb.lock().push(l.message.clone()));

    let received_methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let recv_srv = received_methods.clone();

    let server = tokio::spawn(async move {
        let mut buf = Vec::new();
        while let Ok(Some(bytes)) = read_framed_message(&mut server_read, &mut buf).await {
            let msg: Value = serde_json::from_slice(&bytes).unwrap();
            let method = msg["method"].as_str().unwrap_or("").to_string();
            recv_srv.lock().push(method.clone());

            if let Some(id) = msg.get("id") {
                let result = match method.as_str() {
                    "initialize" => json!({
                        "capabilities": {
                            "textDocumentSync": { "openClose": true, "change": 2, "save": { "includeText": true } },
                            "diagnosticProvider": { "interFileDependencies": false, "workspaceDiagnostics": true }
                        }
                    }),
                    "textDocument/foldingRange" => json!([
                        { "startLine": 0, "endLine": 5, "kind": "region" }
                    ]),
                    "textDocument/selectionRange" => json!([
                        {
                            "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 9 } },
                            "parent": {
                                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 3, "character": 1 } }
                            }
                        }
                    ]),
                    "textDocument/documentHighlight" => json!([
                        { "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 7 } }, "kind": 3 }
                    ]),
                    "textDocument/linkedEditingRange" => json!({
                        "ranges": [
                            { "start": { "line": 0, "character": 1 }, "end": { "line": 0, "character": 4 } },
                            { "start": { "line": 0, "character": 10 }, "end": { "line": 0, "character": 13 } }
                        ]
                    }),
                    "textDocument/documentColor" => json!([
                        {
                            "range": { "start": { "line": 1, "character": 9 }, "end": { "line": 1, "character": 16 } },
                            "color": { "red": 1.0, "green": 0.0, "blue": 0.5, "alpha": 1.0 }
                        }
                    ]),
                    "textDocument/colorPresentation" => json!([
                        { "label": "#ff0080" }
                    ]),
                    "textDocument/rangeFormatting" | "textDocument/onTypeFormatting" => json!([
                        { "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } }, "newText": "  " }
                    ]),
                    "textDocument/diagnostic" => json!({
                        "kind": "full",
                        "resultId": "diag-1",
                        "items": [{
                            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 3 } },
                            "severity": 2,
                            "message": "pull warning"
                        }]
                    }),
                    "workspace/diagnostic" => json!({
                        "items": [{
                            "kind": "unchanged",
                            "uri": "file:///a.rs",
                            "resultId": "diag-1"
                        }]
                    }),
                    "completionItem/resolve" => {
                        let mut item = msg["params"].clone();
                        item["documentation"] = json!("Resolved doc!");
                        item
                    }
                    "codeAction/resolve" => {
                        let mut act = msg["params"].clone();
                        act["edit"] = json!({ "changes": {} });
                        act
                    }
                    "inlayHint/resolve" => {
                        let mut h = msg["params"].clone();
                        h["tooltip"] = json!("Resolved hint tooltip");
                        h
                    }
                    "documentLink/resolve" => {
                        let mut l = msg["params"].clone();
                        l["target"] = json!("https://example.org");
                        l
                    }
                    "workspace/executeCommand" => json!({ "executed": true }),
                    "workspace/willCreateFiles"
                    | "workspace/willRenameFiles"
                    | "workspace/willDeleteFiles" => json!({ "changes": {} }),
                    "shutdown" => Value::Null,
                    _ => Value::Null,
                };
                let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                write_framed_message(&mut server_write, &serde_json::to_vec(&resp).unwrap())
                    .await
                    .unwrap();

                if method == "initialize" {
                    // Emit $/progress Begin -> Report -> End and window/logMessage
                    for notif in [
                        json!({ "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "idx", "value": { "kind": "begin", "title": "Indexing", "percentage": 0 } } }),
                        json!({ "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "idx", "value": { "kind": "report", "message": "50%", "percentage": 50 } } }),
                        json!({ "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "idx", "value": { "kind": "end", "message": "Done" } } }),
                        json!({ "jsonrpc": "2.0", "method": "window/logMessage", "params": { "type": 4, "message": "Server ready" } }),
                    ] {
                        write_framed_message(
                            &mut server_write,
                            &serde_json::to_vec(&notif).unwrap(),
                        )
                        .await
                        .unwrap();
                    }
                }
            } else if method == "textDocument/didChange" {
                // Verify incremental range delta was sent!
                assert!(msg["params"]["contentChanges"][0].get("range").is_some());
            } else if method == "exit" {
                break;
            }
        }
    });

    let caps = client
        .initialize(InitializeParams {
            capabilities: ClientCapabilities::default_lsp_3_17(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(caps.supports_incremental_sync());
    assert!(caps.supports_pull_diagnostics());

    // Incremental didChange + didSave + $/cancelRequest
    let delta = compute_incremental_change("fn main() {}\n", "fn main() { let x = 1; }\n").unwrap();
    client
        .did_change_smart("file:///a.rs", 2, vec![delta], "fn main() { let x = 1; }\n")
        .await
        .unwrap();
    client
        .did_save("file:///a.rs", Some("fn main() { let x = 1; }\n"))
        .await
        .unwrap();
    client.cancel_request(999u64).await.unwrap();

    // Feature requests
    let pos = LspPosition::new(1, 4);
    let range = LspRange::new(LspPosition::new(0, 0), LspPosition::new(2, 0));
    assert_eq!(client.folding_range("file:///a.rs").await.unwrap().len(), 1);
    let sel = client
        .selection_range("file:///a.rs", vec![pos])
        .await
        .unwrap();
    assert!(sel[0].parent.is_some());
    assert_eq!(
        client.document_highlight("file:///a.rs", pos).await.unwrap()[0].kind,
        Some(DocumentHighlightKind::Write)
    );
    assert_eq!(
        client
            .linked_editing_range("file:///a.html", pos)
            .await
            .unwrap()
            .unwrap()
            .ranges
            .len(),
        2
    );
    let colors = client.document_color("file:///a.css").await.unwrap();
    assert_eq!(colors.len(), 1);
    let pres = client
        .color_presentation("file:///a.css", colors[0].color, colors[0].range)
        .await
        .unwrap();
    assert_eq!(pres[0].label, "#ff0080");

    assert_eq!(
        client
            .range_formatting("file:///a.rs", range, FormattingOptions::new(2, true))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        client
            .on_type_formatting("file:///a.rs", pos, ";", FormattingOptions::new(2, true))
            .await
            .unwrap()
            .len(),
        1
    );

    // Pull diagnostics
    let doc_diag = client
        .document_diagnostic("file:///a.rs", None, None)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(doc_diag, DocumentDiagnosticReport::Full { .. }));
    assert_eq!(client.get_diagnostics("file:///a.rs").len(), 1);
    let ws_diag = client
        .workspace_diagnostic(
            None,
            vec![PreviousResultId {
                uri: "file:///a.rs".into(),
                value: "diag-1".into(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(ws_diag.items.len(), 1);

    // Resolve endpoints
    let ci = client
        .completion_item_resolve(&LspCompletionItem::new("foo"))
        .await
        .unwrap();
    assert_eq!(ci.documentation.as_deref(), Some("Resolved doc!"));

    let ca = client
        .code_action_resolve_full(&ResolvableCodeAction {
            title: "Fix".into(),
            kind: None,
            diagnostics: None,
            is_preferred: None,
            edit: None,
            command: None,
            data: Some(json!({ "fixId": 7 })),
        })
        .await
        .unwrap();
    assert!(ca.edit.is_some());

    let ih = client
        .inlay_hint_resolve(&InlayHint {
            position: pos,
            label: InlayHintLabel::String(": i32".into()),
            kind: Some(InlayHintKind::Type),
            text_edits: None,
            padding_left: None,
            padding_right: None,
            tooltip: None,
            data: Some(json!(42)),
        })
        .await
        .unwrap();
    assert_eq!(ih.tooltip.unwrap().value, "Resolved hint tooltip");

    let dl = client
        .document_link_resolve(&DocumentLink {
            range,
            target: None,
            tooltip: None,
            data: Some(json!("link-1")),
        })
        .await
        .unwrap();
    assert_eq!(dl.target.as_deref(), Some("https://example.org"));

    // Workspace & File ops
    client
        .did_change_configuration(json!({ "tabSize": 4 }))
        .await
        .unwrap();
    client
        .did_change_watched_files(vec![FileEvent {
            uri: "file:///a.rs".into(),
            typ: FileChangeType::Changed,
        }])
        .await
        .unwrap();
    let exec_res = client
        .execute_command("rust.run", Some(vec![json!("main")]))
        .await
        .unwrap();
    assert_eq!(exec_res["executed"], json!(true));

    assert!(client
        .will_create_files(vec![FileCreate {
            uri: "file:///new.rs".into()
        }])
        .await
        .unwrap()
        .is_some());
    client
        .did_create_files(vec![FileCreate {
            uri: "file:///new.rs".into(),
        }])
        .await
        .unwrap();
    assert!(client
        .will_rename_files(vec![FileRename {
            old_uri: "file:///new.rs".into(),
            new_uri: "file:///renamed.rs".into()
        }])
        .await
        .unwrap()
        .is_some());
    client
        .did_rename_files(vec![FileRename {
            old_uri: "file:///new.rs".into(),
            new_uri: "file:///renamed.rs".into(),
        }])
        .await
        .unwrap();
    assert!(client
        .will_delete_files(vec![FileDelete {
            uri: "file:///renamed.rs".into()
        }])
        .await
        .unwrap()
        .is_some());
    client
        .did_delete_files(vec![FileDelete {
            uri: "file:///renamed.rs".into(),
        }])
        .await
        .unwrap();

    // Notebook document lifecycle
    client
        .notebook_did_open(DidOpenNotebookDocumentParams {
            notebook_document: NotebookDocument {
                uri: "file:///nb.ipynb".into(),
                notebook_type: "jupyter-notebook".into(),
                version: 1,
                metadata: None,
                cells: vec![NotebookCell {
                    kind: NotebookCellKind::Code,
                    document: "vscode-notebook-cell:/nb.ipynb#c1".into(),
                    metadata: None,
                    execution_summary: None,
                }],
            },
            cell_text_documents: vec![TextDocumentItem {
                uri: "vscode-notebook-cell:/nb.ipynb#c1".into(),
                language_id: "python".into(),
                version: 1,
                text: "x = 1".into(),
            }],
        })
        .await
        .unwrap();
    client
        .notebook_did_change(DidChangeNotebookDocumentParams {
            notebook_document: VersionedNotebookDocumentIdentifier {
                uri: "file:///nb.ipynb".into(),
                version: 2,
            },
            change: NotebookDocumentChangeEvent::default(),
        })
        .await
        .unwrap();
    client
        .notebook_did_save(DidSaveNotebookDocumentParams {
            notebook_document: NotebookDocumentIdentifier {
                uri: "file:///nb.ipynb".into(),
            },
        })
        .await
        .unwrap();
    client
        .notebook_did_close(DidCloseNotebookDocumentParams {
            notebook_document: NotebookDocumentIdentifier {
                uri: "file:///nb.ipynb".into(),
            },
            cell_text_documents: vec![TextDocumentIdentifier {
                uri: "vscode-notebook-cell:/nb.ipynb#c1".into(),
            }],
        })
        .await
        .unwrap();

    client.shutdown().await.unwrap();
    client.exit().await.unwrap();
    server.await.unwrap();

    assert_eq!(progress_events.lock().len(), 3);
    assert!(client.active_progress().is_empty()); // Ended cleanly
    assert_eq!(log_events.lock().as_slice(), &["Server ready".to_string()]);
    let methods = received_methods.lock();
    assert!(methods.contains(&"$/cancelRequest".to_string()));
    assert!(methods.contains(&"notebookDocument/didOpen".to_string()));
    assert!(methods.contains(&"notebookDocument/didClose".to_string()));
}

#[tokio::test]
async fn test_lsp_stderr_continuous_capture_without_deadlock() {
    let (client_read, _server_write) = duplex(1024);
    let (_server_read, client_write) = duplex(1024);
    let (stderr_read, mut stderr_write) = duplex(4096);

    let client = LspClient::from_io_with_stderr(client_read, client_write, Some(stderr_read));
    let mut rx = client.subscribe_stderr();
    let seen_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_cb = seen_count.clone();
    client.on_stderr(move |_line| {
        seen_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });

    let writer = tokio::spawn(async move {
        for i in 0..1200 {
            let line = format!("rust-analyzer stderr line {}\n", i);
            stderr_write.write_all(line.as_bytes()).await.unwrap();
        }
        stderr_write.shutdown().await.unwrap();
    });

    writer.await.unwrap();
    // Wait until callback observes all 1200 lines
    for _ in 0..50 {
        if seen_count.load(std::sync::atomic::Ordering::SeqCst) == 1200 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    assert_eq!(seen_count.load(std::sync::atomic::Ordering::SeqCst), 1200);
    // Bounded ring buffer keeps latest 1000 lines
    let recent = client.recent_stderr();
    assert_eq!(recent.len(), 1000);
    assert_eq!(recent.last().unwrap(), "rust-analyzer stderr line 1199");
    let rx_res = rx.try_recv();
    assert!(
        rx_res.is_ok()
            || matches!(
                rx_res,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
            )
    );
}

#[tokio::test]
async fn test_builtin_core_languages_emmet_and_server_discovery() {
    let mgr = LspClientManager::new();

    // Verify all standard servers are configured by default
    for (lang, cmd) in [
        ("typescript", "typescript-language-server"),
        ("javascript", "typescript-language-server"),
        ("html", "vscode-html-language-server"),
        ("css", "vscode-css-language-server"),
        ("json", "vscode-json-language-server"),
        ("markdown", "marksman"),
        ("rust", "rust-analyzer"),
        ("python", "pyright-langserver"),
        ("go", "gopls"),
        ("cpp", "clangd"),
    ] {
        assert_eq!(mgr.get_config(lang).unwrap().command, cmd);
    }

    // 1. JSON schema diagnostics & formatting
    let bad_pkg = r#"{"name": 123, "type": "invalid"}"#;
    mgr.did_open_document("file:///proj/package.json", "json", 1, bad_pkg)
        .await
        .unwrap();
    let diag_report = mgr
        .request_document_diagnostic("file:///proj/package.json", "json", None, None)
        .await
        .unwrap()
        .unwrap();
    let DocumentDiagnosticReport::Full { items, .. } = diag_report else {
        panic!("expected Full report");
    };
    assert!(items.iter().any(|d| d.message.contains("expected string")));
    assert!(items.iter().any(|d| d.message.contains("enum")));

    let edits = mgr
        .request_formatting(
            "file:///proj/package.json",
            "json",
            FormattingOptions::new(2, true),
        )
        .await
        .unwrap();
    assert_eq!(edits.len(), 1);
    assert!(edits[0].new_text.contains("\n  \"name\": 123"));

    // 2. HTML + Emmet expansion + linked editing + diagnostics
    let emmet_html = expand_emmet_html("ul#nav>li.item*2>a[href=#]{Link $}").unwrap();
    assert!(emmet_html.contains("<ul id=\"nav\">"));
    assert!(emmet_html.contains("<li class=\"item\">"));
    assert!(emmet_html.contains("<a href=\"#\">Link 1</a>"));
    assert!(emmet_html.contains("<a href=\"#\">Link 2</a>"));
    assert!(expand_emmet_html("!").unwrap().contains("<!DOCTYPE html>"));

    let html_doc = "<div>\n  <span>hello</span>\n</div>\n";
    mgr.did_open_document("file:///index.html", "html", 1, html_doc)
        .await
        .unwrap();
    let linked = mgr
        .request_linked_editing_range("file:///index.html", "html", LspPosition::new(1, 4))
        .await
        .unwrap()
        .expect("linked editing for <span>");
    assert_eq!(linked.ranges.len(), 2);

    // 3. CSS + Emmet CSS + documentColor + colorPresentation
    assert_eq!(expand_emmet_css("df").as_deref(), Some("display: flex;"));
    assert_eq!(
        expand_emmet_css("p8-16").as_deref(),
        Some("padding: 8px 16px;")
    );
    assert_eq!(expand_emmet_css("w100p").as_deref(), Some("width: 100%;"));

    let css_doc = ".btn {\n  color: #ff0080;\n  background: rgb(10, 20, 30);\n}\n";
    mgr.did_open_document("file:///style.css", "css", 1, css_doc)
        .await
        .unwrap();
    let colors = mgr
        .request_document_colors("file:///style.css", "css")
        .await
        .unwrap();
    assert_eq!(colors.len(), 2);
    let pres = mgr
        .request_color_presentations("file:///style.css", "css", colors[0].color, colors[0].range)
        .await
        .unwrap();
    assert!(pres.iter().any(|p| p.label == "#ff0080"));

    // 4. Markdown outline, links, folding
    let md_doc = "# Title\nSee [Rust](https://rust-lang.org)\n## Section\n```rs\nfn a() {}\n```\n";
    mgr.did_open_document("file:///README.md", "markdown", 1, md_doc)
        .await
        .unwrap();
    let md_syms = mgr
        .request_document_symbols("file:///README.md", "markdown")
        .await
        .unwrap();
    assert_eq!(md_syms.len(), 2);
    let md_links = mgr
        .request_document_links("file:///README.md", "markdown")
        .await
        .unwrap();
    assert_eq!(md_links[0].target.as_deref(), Some("https://rust-lang.org"));
    let md_folds = mgr
        .request_folding_ranges("file:///README.md", "markdown")
        .await
        .unwrap();
    assert!(md_folds.len() >= 2);

    // 5. TypeScript symbols & static diagnostics
    let ts_doc = "export interface User { id: number; }\nconst x = 1;\nconst x = 2;\nexport function greet() { return x; }\n";
    mgr.did_open_document("file:///app.ts", "typescript", 1, ts_doc)
        .await
        .unwrap();
    let ts_syms = mgr
        .request_document_symbols("file:///app.ts", "typescript")
        .await
        .unwrap();
    assert!(ts_syms.iter().any(|s| s.name == "User" && s.kind == SymbolKind::Interface));
    assert!(ts_syms.iter().any(|s| s.name == "greet" && s.kind == SymbolKind::Function));
    let ts_diags = mgr.builtin_service().diagnostics("file:///app.ts");
    assert!(ts_diags.iter().any(|d| d.message.contains("redeclare")));

    // 6. Auto-discovery in workspace node_modules/.bin
    let temp = std::env::temp_dir().join(format!("rustcode_lsp_disc_{}", std::process::id()));
    let bin_dir = temp.join("node_modules").join(".bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_bin = if cfg!(windows) {
        bin_dir.join("typescript-language-server.cmd")
    } else {
        bin_dir.join("typescript-language-server")
    };
    std::fs::write(&fake_bin, "echo ok").unwrap();
    let resolved = resolve_server_binary("typescript-language-server", Some(&temp), &[]).unwrap();
    assert_eq!(resolved.source, ServerBinarySource::WorkspaceLocal);
    let _ = std::fs::remove_dir_all(&temp);
}
