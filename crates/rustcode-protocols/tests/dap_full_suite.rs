//! Comprehensive M6.2 integration tests for Full DAP Protocol, launch.json, and js-debug / Node Inspector bridge.

use parking_lot::Mutex;
use rustcode_protocols::codec::{read_framed_message, write_framed_message};
use rustcode_protocols::dap::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{duplex, AsyncWriteExt};

#[tokio::test]
async fn test_dap_reverse_requests_run_in_terminal_and_start_debugging() {
    let (client_io, server_io) = duplex(64 * 1024);
    let (c_read, c_write) = tokio::io::split(client_io);
    let client = DapClient::from_io(c_read, c_write);

    let captured_terminal_args = Arc::new(Mutex::new(Vec::<String>::new()));
    let term_cb = captured_terminal_args.clone();
    client.on_run_in_terminal(move |args| {
        *term_cb.lock() = args.args.clone();
        Ok(RunInTerminalResponseBody {
            process_id: Some(4242),
            shell_process_id: Some(1001),
        })
    });

    let captured_child_debug = Arc::new(Mutex::new(Option::<String>::None));
    let child_cb = captured_child_debug.clone();
    client.on_start_debugging(move |args| {
        *child_cb.lock() = Some(args.request.clone());
        Ok(())
    });

    let server_task = tokio::spawn(async move {
        let (mut s_read, mut s_write) = tokio::io::split(server_io);
        let mut buf = Vec::new();

        // 1. Read initialize request and verify client advertises reverse-request support
        let raw = read_framed_message(&mut s_read, &mut buf)
            .await
            .unwrap()
            .unwrap();
        let req: DapMessage = serde_json::from_slice(&raw).unwrap();
        let DapMessage::Request {
            seq,
            command,
            arguments,
        } = req
        else {
            panic!("expected Request");
        };
        assert_eq!(command, "initialize");
        let args_val = arguments.unwrap();
        assert_eq!(args_val["supportsRunInTerminalRequest"], json!(true));
        assert_eq!(args_val["supportsStartDebuggingRequest"], json!(true));

        let init_resp = DapMessage::Response {
            seq: 1,
            request_seq: seq,
            success: true,
            command,
            message: None,
            body: Some(json!({ "supportsConfigurationDoneRequest": true })),
        };
        write_framed_message(&mut s_write, &serde_json::to_vec(&init_resp).unwrap())
            .await
            .unwrap();

        // 2. Adapter sends reverse requests: runInTerminal, startDebugging, and unknown command
        let rev_reqs = vec![
            DapMessage::Request {
                seq: 50,
                command: "runInTerminal".to_string(),
                arguments: Some(json!({
                    "kind": "integrated",
                    "title": "Node Target",
                    "cwd": "/workspace",
                    "args": ["node", "index.js"]
                })),
            },
            DapMessage::Request {
                seq: 51,
                command: "startDebugging".to_string(),
                arguments: Some(json!({
                    "configuration": { "type": "pwa-node", "name": "Child Worker" },
                    "request": "attach"
                })),
            },
            DapMessage::Request {
                seq: 52,
                command: "unknownReverseCmd".to_string(),
                arguments: None,
            },
        ];
        for r in &rev_reqs {
            write_framed_message(&mut s_write, &serde_json::to_vec(r).unwrap())
                .await
                .unwrap();
        }

        // Read all 3 responses from DapClient
        let mut resps = std::collections::HashMap::<i64, DapMessage>::new();
        for _ in 0..3 {
            let raw_r = read_framed_message(&mut s_read, &mut buf)
                .await
                .unwrap()
                .unwrap();
            let msg: DapMessage = serde_json::from_slice(&raw_r).unwrap();
            if let DapMessage::Response { request_seq, .. } = msg {
                resps.insert(request_seq, msg);
            }
        }

        match &resps[&50] {
            DapMessage::Response {
                success,
                command,
                body,
                ..
            } => {
                assert!(*success);
                assert_eq!(command, "runInTerminal");
                let b = body.as_ref().unwrap();
                assert_eq!(b["processId"], json!(4242));
                assert_eq!(b["shellProcessId"], json!(1001));
            }
            _ => panic!("expected response"),
        }
        match &resps[&51] {
            DapMessage::Response {
                success, command, ..
            } => {
                assert!(*success);
                assert_eq!(command, "startDebugging");
            }
            _ => panic!("expected response"),
        }
        match &resps[&52] {
            DapMessage::Response {
                success, message, ..
            } => {
                assert!(!*success);
                assert!(message.as_deref().unwrap().contains("Unsupported"));
            }
            _ => panic!("expected response"),
        }
    });

    client
        .initialize(InitializeRequestArguments {
            adapter_id: "pwa-node".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

    server_task.await.unwrap();
    assert_eq!(
        captured_terminal_args.lock().as_slice(),
        &["node".to_string(), "index.js".to_string()]
    );
    assert_eq!(captured_child_debug.lock().as_deref(), Some("attach"));
}

#[tokio::test]
async fn test_dap_stderr_capture_emits_structured_events() {
    let (client_io, _server_io) = duplex(1024);
    let (c_read, c_write) = tokio::io::split(client_io);
    let (stderr_read, mut stderr_write) = duplex(4096);

    let client = DapClient::from_io_with_stderr(c_read, c_write, Some(stderr_read));
    let mut rx = client.subscribe_stderr();

    let stderr_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let se_cb = stderr_events.clone();
    client.on_stderr(move |ev| se_cb.lock().push(ev.line.clone()));

    let typed_stderr = Arc::new(Mutex::new(Vec::<String>::new()));
    let ts_cb = typed_stderr.clone();
    client.add_typed_event_listener(move |ev| {
        if let DapEvent::Stderr(body) = ev {
            ts_cb.lock().push(body.line.clone());
        }
    });

    let console_output = Arc::new(Mutex::new(Vec::<String>::new()));
    let co_cb = console_output.clone();
    client.add_event_listener(move |msg| {
        if let DapMessage::Event { event, body: Some(b), .. } = msg {
            if event == "output" && b.get("category").and_then(|c| c.as_str()) == Some("stderr") {
                co_cb
                    .lock()
                    .push(b["output"].as_str().unwrap_or("").to_string());
            }
        }
    });

    stderr_write
        .write_all(b"adapter warning 1\nadapter warning 2\n")
        .await
        .unwrap();
    stderr_write.shutdown().await.unwrap();

    let first = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.line, "adapter warning 1");

    for _ in 0..30 {
        if stderr_events.lock().len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    assert_eq!(
        stderr_events.lock().as_slice(),
        &["adapter warning 1".to_string(), "adapter warning 2".to_string()]
    );
    assert_eq!(typed_stderr.lock().len(), 2);
    assert_eq!(console_output.lock().len(), 2);
    assert_eq!(client.recent_stderr().len(), 2);
}

#[tokio::test]
async fn test_dap_all_extended_requests_and_events() {
    let (client_io, server_io) = duplex(64 * 1024);
    let (c_read, c_write) = tokio::io::split(client_io);
    let client = DapClient::from_io(c_read, c_write);

    let typed_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let te_cb = typed_events.clone();
    client.add_typed_event_listener(move |ev| {
        let tag = match ev {
            DapEvent::LoadedSource(_) => "loadedSource",
            DapEvent::Module(_) => "module",
            DapEvent::Memory(_) => "memory",
            DapEvent::Invalidated(_) => "invalidated",
            DapEvent::ProgressStart(_) => "progressStart",
            DapEvent::ProgressUpdate(_) => "progressUpdate",
            DapEvent::ProgressEnd(_) => "progressEnd",
            DapEvent::Capabilities(_) => "capabilities",
            DapEvent::Process(_) => "process",
            DapEvent::Breakpoint(_) => "breakpoint",
            _ => "other",
        };
        te_cb.lock().push(tag.to_string());
    });

    let server_task = tokio::spawn(async move {
        let (mut s_read, mut s_write) = tokio::io::split(server_io);
        let mut buf = Vec::new();
        let mut out_seq = 100i64;

        // Emit all new DAP events up front
        let events = vec![
            ("loadedSource", json!({ "reason": "new", "source": { "name": "main.rs", "path": "/src/main.rs" } })),
            ("module", json!({ "reason": "new", "module": { "id": 1, "name": "app.exe" } })),
            ("memory", json!({ "memoryReference": "0x1000", "offset": 0, "count": 16 })),
            ("invalidated", json!({ "areas": ["variables"], "threadId": 1 })),
            ("progressStart", json!({ "progressId": "p1", "title": "Loading symbols" })),
            ("progressUpdate", json!({ "progressId": "p1", "percentage": 50 })),
            ("progressEnd", json!({ "progressId": "p1", "message": "Done" })),
            ("capabilities", json!({ "capabilities": { "supportsTerminateRequest": true, "supportsSetVariable": true } })),
            ("process", json!({ "name": "app", "systemProcessId": 999 })),
            ("breakpoint", json!({ "reason": "changed", "breakpoint": { "id": 1, "verified": true, "line": 12 } })),
        ];
        for (ev_name, body) in events {
            out_seq += 1;
            let msg = DapMessage::Event {
                seq: out_seq,
                event: ev_name.to_string(),
                body: Some(body),
            };
            write_framed_message(&mut s_write, &serde_json::to_vec(&msg).unwrap())
                .await
                .unwrap();
        }

        while let Ok(Some(bytes)) = read_framed_message(&mut s_read, &mut buf).await {
            let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
            let DapMessage::Request { seq, command, .. } = msg else {
                continue;
            };
            out_seq += 1;
            let body: Option<Value> = match command.as_str() {
                "setFunctionBreakpoints" => Some(json!({ "breakpoints": [{ "verified": true, "id": 1 }] })),
                "setExceptionBreakpoints" => Some(json!({ "breakpoints": [{ "verified": true, "id": 2 }] })),
                "dataBreakpointInfo" => Some(json!({
                    "dataId": "watch-0x100",
                    "description": "x (write)",
                    "accessTypes": ["read", "write", "readWrite"],
                    "canPersist": true
                })),
                "setDataBreakpoints" => Some(json!({ "breakpoints": [{ "verified": true, "id": 3 }] })),
                "setVariable" => Some(json!({ "value": "99", "type": "number", "variablesReference": 0 })),
                "setExpression" => Some(json!({ "value": "123", "type": "number" })),
                "loadedSources" => Some(json!({ "sources": [{ "name": "a.js", "path": "/a.js" }] })),
                "exceptionInfo" => Some(json!({
                    "exceptionId": "TypeError",
                    "description": "Cannot read property",
                    "breakMode": "unhandled",
                    "details": { "message": "null deref", "typeName": "TypeError" }
                })),
                "completions" => Some(json!({
                    "targets": [{ "label": "console.log", "type": "function" }]
                })),
                "disassemble" => Some(json!({
                    "instructions": [{ "address": "0x1000", "instruction": "mov eax, 1", "instructionBytes": "b8 01 00 00 00" }]
                })),
                "readMemory" => Some(json!({ "address": "0x1000", "data": "AQIDBA==" })),
                "writeMemory" => Some(json!({ "offset": 0, "bytesWritten": 4 })),
                "gotoTargets" => Some(json!({ "targets": [{ "id": 7, "label": "line 10", "line": 10 }] })),
                "stepInTargets" => Some(json!({ "targets": [{ "id": 8, "label": "foo()" }] })),
                "modules" => Some(json!({ "modules": [{ "id": "m1", "name": "libc.so" }], "totalModules": 1 })),
                "source" => Some(json!({ "content": "let x = 1;" })),
                "terminate" | "restartFrame" | "goto" | "pause" | "stepBack" | "reverseContinue" => None,
                "disconnect" => {
                    let resp = DapMessage::Response {
                        seq: out_seq,
                        request_seq: seq,
                        success: true,
                        command,
                        message: None,
                        body: None,
                    };
                    write_framed_message(&mut s_write, &serde_json::to_vec(&resp).unwrap())
                        .await
                        .unwrap();
                    break;
                }
                _ => None,
            };
            let resp = DapMessage::Response {
                seq: out_seq,
                request_seq: seq,
                success: true,
                command,
                message: None,
                body,
            };
            write_framed_message(&mut s_write, &serde_json::to_vec(&resp).unwrap())
                .await
                .unwrap();
        }
    });

    assert_eq!(
        client
            .set_function_breakpoints(&[FunctionBreakpoint::new("main")])
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        client
            .set_exception_breakpoints(&["uncaught".into()], None, None)
            .await
            .unwrap()
            .len(),
        1
    );
    let db_info = client
        .data_breakpoint_info(DataBreakpointInfoArguments {
            variables_reference: Some(1),
            name: "x".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(db_info.data_id.as_deref(), Some("watch-0x100"));
    assert_eq!(
        client
            .set_data_breakpoints(&[DataBreakpoint {
                data_id: "watch-0x100".into(),
                access_type: Some(DataBreakpointAccessType::Write),
                condition: None,
                hit_condition: None,
            }])
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(client.set_variable(1, "x", "99").await.unwrap().value, "99");
    assert_eq!(
        client.set_expression("obj.a", "123", Some(1)).await.unwrap().value,
        "123"
    );
    assert_eq!(client.loaded_sources().await.unwrap().len(), 1);
    let exc = client.exception_info(1).await.unwrap();
    assert_eq!(exc.exception_id, "TypeError");
    assert_eq!(exc.break_mode, ExceptionBreakMode::Unhandled);
    assert_eq!(client.completions("cons", 4, Some(1), None).await.unwrap()[0].label, "console.log");
    client.restart_frame(1).await.unwrap();
    let instrs = client
        .disassemble(DisassembleArguments {
            memory_reference: "0x1000".into(),
            offset: Some(0),
            instruction_offset: Some(0),
            instruction_count: 1,
            resolve_symbols: Some(true),
        })
        .await
        .unwrap();
    assert_eq!(instrs[0].instruction, "mov eax, 1");
    assert_eq!(
        client.read_memory("0x1000", Some(0), 4).await.unwrap().data.as_deref(),
        Some("AQIDBA==")
    );
    assert_eq!(
        client
            .write_memory("0x1000", Some(0), "AQIDBA==", Some(false))
            .await
            .unwrap()
            .bytes_written,
        Some(4)
    );
    let targets = client
        .goto_targets(
            Source {
                name: Some("a.js".into()),
                path: Some("/a.js".into()),
                source_reference: None,
            },
            10,
            None,
        )
        .await
        .unwrap();
    client.goto(1, targets[0].id).await.unwrap();
    assert_eq!(client.step_in_targets(1).await.unwrap()[0].label, "foo()");
    let mods = client.modules(Some(0), Some(10)).await.unwrap();
    assert_eq!(mods.modules[0].name, "libc.so");
    assert_eq!(
        client
            .source(Source {
                name: None,
                path: None,
                source_reference: Some(5)
            })
            .await
            .unwrap()
            .content,
        "let x = 1;"
    );
    client.pause(1).await.unwrap();
    client.step_back(1).await.unwrap();
    client.reverse_continue(1).await.unwrap();
    client.terminate(Some(false)).await.unwrap();
    client.disconnect(false).await.unwrap();
    server_task.await.unwrap();

    // Capabilities event updated client capabilities
    assert_eq!(client.capabilities().unwrap().supports_terminate_request, Some(true));
    let evs = typed_events.lock();
    for expected in [
        "loadedSource",
        "module",
        "memory",
        "invalidated",
        "progressStart",
        "progressUpdate",
        "progressEnd",
        "capabilities",
        "process",
        "breakpoint",
    ] {
        assert!(evs.contains(&expected.to_string()), "missing event {}", expected);
    }
}

#[test]
fn test_launch_json_compounds_inputs_multi_root_and_all_variables() {
    let jsonc = r#"{
        "version": "0.2.0",
        "configurations": [
            {
                "name": "Server",
                "type": "pwa-node",
                "request": "launch",
                "program": "${workspaceFolder}${pathSeparator}src${/}server.js",
                "args": [
                    "--rel=${relativeFile}",
                    "--reldir=${relativeFileDirname}",
                    "--fw=${fileWorkspaceFolder}",
                    "--line=${lineNumber}",
                    "--sel=${selectedText}",
                    "--cwd=${cwd}",
                    "--exec=${execPath}",
                    "--cfg=${config:debug.port}",
                    "--port=${input:portNum}",
                    "--env=${input:targetEnv}",
                    "--cmd=${command:pickProcess}",
                    "--other=${workspaceFolder:client}"
                ],
                "preLaunchTask": "build:${workspaceFolderBasename}",
                "postDebugTask": "cleanup:${input:targetEnv}"
            },
            {
                "name": "Worker",
                "type": "node",
                "request": "launch",
                "program": "${workspaceFolder}/worker.js"
            }
        ],
        "compounds": [
            {
                "name": "Full Stack",
                "configurations": ["Server", { "name": "Worker" }],
                "preLaunchTask": "build-all",
                "stopAll": true
            }
        ],
        "inputs": [
            {
                "id": "portNum",
                "type": "promptString",
                "description": "Server port",
                "default": "8080",
                "password": false
            },
            {
                "id": "targetEnv",
                "type": "pickString",
                "description": "Environment",
                "options": ["dev", { "label": "Production", "value": "prod" }],
                "default": "dev"
            },
            {
                "id": "pidInput",
                "type": "command",
                "command": "pickProcess"
            }
        ]
    }"#;

    let parsed = parse_launch_json(jsonc).unwrap();
    assert_eq!(parsed.configurations.len(), 2);
    assert_eq!(parsed.compounds.len(), 1);
    assert_eq!(parsed.inputs.len(), 3);
    assert!(parsed.compounds[0].stop_all);
    assert_eq!(
        parsed.configurations[0].post_debug_task(),
        Some("cleanup:${input:targetEnv}")
    );
    assert_eq!(
        parsed.configurations[0].referenced_input_ids(),
        vec!["portNum".to_string(), "targetEnv".to_string()]
    );

    let ws_root = PathBuf::from("/workspace/backend");
    let client_root = PathBuf::from("/workspace/client");
    let active_file = ws_root.join("src").join("routes").join("api.js");
    let ctx = LaunchVariableContext::new(&ws_root)
        .with_active_file(&active_file)
        .with_workspace_folder("client", &client_root)
        .with_cwd("/run/cwd")
        .with_line_number(42)
        .with_selected_text("mySymbol")
        .with_exec_path("/usr/bin/rustcode")
        .with_config("debug.port", "9229")
        .with_input("targetEnv", "prod")
        .with_command_value("pickProcess", "12345");

    let resolved = parsed.resolve(&ctx);
    let srv = &resolved.configurations[0];
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        srv.program.as_deref(),
        Some(format!("/workspace/backend{}src{}server.js", sep, sep).as_str())
    );
    assert_eq!(srv.pre_launch_task.as_deref(), Some("build:backend"));
    assert_eq!(srv.post_debug_task(), Some("cleanup:prod"));
    assert!(srv.args.iter().any(|a| a.starts_with("--rel=src")));
    assert!(srv.args.iter().any(|a| a.starts_with("--reldir=src")));
    assert!(srv.args.contains(&"--fw=/workspace/backend".to_string()));
    assert!(srv.args.contains(&"--line=42".to_string()));
    assert!(srv.args.contains(&"--sel=mySymbol".to_string()));
    assert!(srv.args.contains(&"--cwd=/run/cwd".to_string()));
    assert!(srv.args.contains(&"--exec=/usr/bin/rustcode".to_string()));
    assert!(srv.args.contains(&"--cfg=9229".to_string()));
    assert!(srv.args.contains(&"--port=8080".to_string())); // fell back to LaunchInput default!
    assert!(srv.args.contains(&"--env=prod".to_string()));
    assert!(srv.args.contains(&"--cmd=12345".to_string()));
    assert!(srv.args.contains(&"--other=/workspace/client".to_string()));

    // Resolve compound sessions
    let plan = parsed
        .resolve_compound("Full Stack", Some(&ws_root), &[])
        .unwrap();
    assert!(plan.stop_all);
    assert_eq!(plan.pre_launch_task.as_deref(), Some("build-all"));
    assert_eq!(plan.sessions.len(), 2);

    // Multi-root folder discovery + .code-workspace launch section
    let temp = std::env::temp_dir().join(format!("rustcode_multiroot_launch_{}", std::process::id()));
    let f1 = temp.join("api");
    let f2 = temp.join("web");
    std::fs::create_dir_all(f1.join(".vscode")).unwrap();
    std::fs::create_dir_all(f2.join(".vscode")).unwrap();
    std::fs::write(
        f1.join(".vscode").join("launch.json"),
        r#"{ "configurations": [{ "name": "API", "type": "pwa-node", "request": "launch" }] }"#,
    )
    .unwrap();
    std::fs::write(
        f2.join(".vscode").join("launch.json"),
        r#"{ "configurations": [{ "name": "Web", "type": "pwa-chrome", "request": "launch" }] }"#,
    )
    .unwrap();
    let discovered = discover_workspace_launch_configs(&[f1.clone(), f2.clone()]);
    assert_eq!(discovered.len(), 2);

    let ws_file = r#"{
        "folders": [{ "path": "api" }, { "path": "web" }],
        "launch": {
            "compounds": [{
                "name": "API + Web",
                "configurations": [
                    { "name": "API", "folder": "api" },
                    { "name": "Web", "folder": "web" }
                ],
                "stopAll": true
            }]
        }
    }"#;
    let ws_launch = parse_code_workspace_launch(ws_file).unwrap().unwrap();
    let multi_plan = ws_launch
        .resolve_compound("API + Web", None, &discovered)
        .unwrap();
    assert_eq!(multi_plan.sessions.len(), 2);
    assert_eq!(multi_plan.sessions[0].1.name, "API");
    assert_eq!(multi_plan.sessions[1].1.name, "Web");
    let _ = std::fs::remove_dir_all(&temp);
}

#[tokio::test]
async fn test_js_debug_resolver_all_types_and_real_node_inspector_dap_e2e() {
    // 1. All 6 adapter types recognized
    for ty in [
        "pwa-node",
        "node",
        "pwa-chrome",
        "pwa-msedge",
        "pwa-extensionHost",
        "node-terminal",
    ] {
        assert!(JsDebugAdapterKind::is_js_debug_type(ty));
    }

    // 2. Resolver discovers bundled dapDebugServer.js when present
    if find_node_binary(None).is_none() {
        return;
    }
    let temp = std::env::temp_dir().join(format!("rustcode_jsdebug_test_{}", std::process::id()));
    let fake_bundle = temp.join("js-debug").join("src");
    std::fs::create_dir_all(&fake_bundle).unwrap();
    let fake_script = fake_bundle.join("dapDebugServer.js");
    std::fs::write(&fake_script, "// mock").unwrap();

    let resolved = resolve_js_debug_adapter(&JsDebugSearchOptions {
        explicit_server_path: Some(temp.join("js-debug")),
        ..Default::default()
    })
    .unwrap();
    match resolved {
        JsDebugResolution::DapDebugServer {
            server_script,
            source,
            ..
        } => {
            assert_eq!(server_script, fake_script);
            assert_eq!(source, JsDebugServerSource::ExplicitPath);
        }
        other => panic!("expected DapDebugServer, got {:?}", other),
    }

    // 3. Real E2E debugging session via built-in Node Inspector CDP <-> DAP bridge!
    let script_path = temp.join("debug_target.js");
    std::fs::write(
        &script_path,
        "function compute(a, b) {\n\
           let total = a + b;\n\
           let bump = 1;\n\
           let out = total + bump;\n\
           return out;\n\
         }\n\
         const answer = compute(20, 22);\n\
         console.log('ANSWER=' + answer);\n",
    )
    .unwrap();

    let client = launch_js_debug(
        JsDebugAdapterKind::PwaNode,
        Some(temp.clone()),
        &JsDebugSearchOptions {
            prefer_builtin_bridge: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (stopped_tx, mut stopped_rx) = tokio::sync::mpsc::unbounded_channel::<StoppedEventBody>();
    let (term_tx, mut term_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let outputs = Arc::new(Mutex::new(Vec::<String>::new()));
    let outputs_cb = outputs.clone();

    client.add_typed_event_listener(move |ev| match ev {
        DapEvent::Stopped(body) => {
            let _ = stopped_tx.send(body.clone());
        }
        DapEvent::Terminated(_) => {
            let _ = term_tx.send(());
        }
        DapEvent::Output(body) => {
            outputs_cb.lock().push(body.output.clone());
        }
        _ => {}
    });

    let caps = client
        .initialize(InitializeRequestArguments {
            adapter_id: "pwa-node".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(caps.supports_configuration_done_request, Some(true));
    assert_eq!(caps.supports_set_variable, Some(true));

    // Launch the real JS script
    client
        .launch(json!({
            "type": "pwa-node",
            "request": "launch",
            "program": script_path.to_string_lossy(),
            "cwd": temp.to_string_lossy(),
            "stopOnEntry": false
        }))
        .await
        .unwrap();

    // Set breakpoint on line 3 (`return total;`)
    let bps = client
        .set_breakpoints(&script_path.to_string_lossy(), &[SourceBreakpoint::new(3)])
        .await
        .unwrap();
    assert_eq!(bps.len(), 1);
    assert!(bps[0].verified);

    // Let execution run to breakpoint
    client.configuration_done().await.unwrap();

    let stopped = tokio::time::timeout(std::time::Duration::from_secs(10), stopped_rx.recv())
        .await
        .expect("timed out waiting for Node breakpoint stop")
        .expect("stopped channel closed");
    assert_eq!(stopped.thread_id, Some(1));

    // Inspect threads, stackTrace, scopes, and variables!
    let threads = client.threads().await.unwrap();
    assert_eq!(threads.len(), 1);

    let frames = client.stack_trace(1).await.unwrap();
    assert!(!frames.is_empty());
    assert_eq!(frames[0].name, "compute");
    assert_eq!(frames[0].line, 3);

    let scopes = client.scopes(frames[0].id).await.unwrap();
    assert!(!scopes.is_empty());
    let local_scope = &scopes[0];
    let vars = client.variables(local_scope.variables_reference).await.unwrap();
    assert!(vars.iter().any(|v| v.name == "total" && v.value == "42"));

    // Modify `total` from 42 to 100 via real DAP `setVariable` -> CDP `Debugger.setVariableValue`!
    client
        .set_variable(local_scope.variables_reference, "total", "100")
        .await
        .unwrap();
    let eval = client.evaluate("total", Some(frames[0].id)).await.unwrap();
    assert_eq!(eval.result, "100");

    // Check loadedSources contains our script
    let loaded = client.loaded_sources().await.unwrap();
    assert!(loaded.iter().any(|s| {
        s.path
            .as_deref()
            .is_some_and(|p| p.ends_with("debug_target.js"))
    }));

    // Resume and verify modified value `ANSWER=100` is printed to stdout!
    client.continue_execution(1).await.unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), term_rx.recv()).await;

    // Give stdout reader a brief moment to flush
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let combined_out = outputs.lock().join("");
    assert!(
        combined_out.contains("ANSWER=101"),
        "expected modified variable output ANSWER=101, got: {:?}",
        combined_out
    );

    let _ = client.disconnect(false).await;
    let _ = std::fs::remove_dir_all(&temp);
}
