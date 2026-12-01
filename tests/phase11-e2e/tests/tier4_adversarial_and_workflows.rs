//! Tier 4 — adversarial inputs and cross-milestone workflows: hostile tunnel frames,
//! large/concurrent remote I/O, tunnel loss mid-session, malformed conflict markers,
//! failing tasks, and locale resolution edge cases.

use phase11_e2e::{headless_window, tick_until, TempWorkspace};
use rustcode_app::remote::{RemoteSession, STATUS_REMOTE_ID};
use rustcode_editor::merge::parse_merge_conflicts;
use rustcode_platform::workspace_fs;
use rustcode_remote::workspace::block_on_handle;
use rustcode_remote::{RemoteAuthority, RemoteClient, RemoteConnection, RemoteServer, ServerConfig};
use rustcode_workbench::{parse_tasks_json, TaskRunStatus, TaskRunner, TaskVariableContext};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn server_survives_hostile_frames_and_keeps_serving() {
    let rt = runtime();
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = RemoteServer::new(ServerConfig::default()).serve_tcp(listener).await;
        });

        let hostile: [&[u8]; 4] = [
            b"Content-Length: 5\r\n\r\n\xc1\xc1\xc1\xc1\xc1",
            b"Content-Length: notanumber\r\n\r\n",
            b"Content-Length: 999999999999\r\n\r\n",
            b"garbage without any header terminator",
        ];
        for payload in hostile {
            let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            sock.write_all(payload).await.unwrap();
            let _ = sock.shutdown().await;
            let mut sink = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(5), sock.read_to_end(&mut sink)).await;
        }

        // The listener still accepts and serves well-formed clients.
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (r, w) = stream.into_split();
        let client = RemoteClient::connect_io(r, w, None).await.unwrap();
        assert!(client.ping().await.is_ok());
        client.shutdown().await;
    });
}

#[test]
fn large_and_concurrent_remote_file_io() {
    let rt = runtime();
    let ws = TempWorkspace::new("p11_bulk");
    let client = Arc::new(rt.block_on(async {
        let (a, b) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(b);
        tokio::spawn(RemoteServer::new(ServerConfig::default()).serve(sr, sw).wait());
        let (cr, cw) = tokio::io::split(a);
        RemoteClient::connect_io(cr, cw, None).await.unwrap()
    }));
    let fs = client.fs();

    // 20 MiB binary round trip.
    let big: Vec<u8> = (0..20 * 1024 * 1024u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let big_path = ws.path().join("big.bin").display().to_string();
    rt.block_on(fs.write_file(&big_path, &big, true, true)).unwrap();
    assert_eq!(rt.block_on(fs.read_file(&big_path)).unwrap(), big);

    // 64 concurrent writes + reads on distinct files.
    rt.block_on(async {
        let mut tasks = Vec::new();
        for i in 0..64 {
            let fs = fs.clone();
            let path = ws.path().join(format!("f{i}.txt")).display().to_string();
            tasks.push(tokio::spawn(async move {
                fs.write_file(&path, format!("payload-{i}").as_bytes(), true, true)
                    .await
                    .unwrap();
                fs.read_to_string(&path).await.unwrap()
            }));
        }
        for (i, t) in tasks.into_iter().enumerate() {
            assert_eq!(t.await.unwrap(), format!("payload-{i}"));
        }
    });
    assert_eq!(client.mux().pending_requests(), 0);
}

#[test]
fn tunnel_loss_mid_session_marks_window_disconnected() {
    let (_ctx, mut window, mut rt_loop) = headless_window();
    let handle = rt_loop.tokio_handle().clone();
    let ws = TempWorkspace::new("p11_disconnect");
    ws.write_file("a.txt", "alive");

    let (client, server_mux) = block_on_handle(&handle, Duration::from_secs(10), async {
        let (a, b) = tokio::io::duplex(256 * 1024);
        let (sr, sw) = tokio::io::split(b);
        let session = RemoteServer::new(ServerConfig::default()).serve(sr, sw);
        let server_mux = session.mux().clone();
        tokio::spawn(session.wait());
        let (cr, cw) = tokio::io::split(a);
        Ok((RemoteClient::connect_io(cr, cw, None).await?, server_mux))
    })
    .unwrap();
    let authority = RemoteAuthority::parse("ssh-remote+flaky-host").unwrap();
    let session = RemoteSession::from_connection(
        handle.clone(),
        RemoteConnection {
            authority: authority.clone(),
            client: Arc::new(client),
            dev_container: None,
            default_folder: Some(ws.path().display().to_string()),
        },
    );
    let root = session.workspace_path(&ws.path().display().to_string());
    rt_loop.attach_remote_session(&mut window, session, &[]);
    assert_eq!(workspace_fs::read_to_string(workspace_fs::join(&root, "a.txt")).unwrap(), "alive");

    // Kill the tunnel from the server side.
    server_mux.shutdown();
    assert!(tick_until(&mut rt_loop, &mut window, Duration::from_secs(10), |_, w| {
        w.view
            .status_bar
            .model
            .item(STATUS_REMOTE_ID)
            .is_some_and(|i| i.text.starts_with("$(warning) Disconnected"))
    }));
    // Remote I/O fails fast instead of hanging the UI.
    let started = std::time::Instant::now();
    assert!(workspace_fs::read_to_string(workspace_fs::join(&root, "a.txt")).is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
    rt_loop.close_remote(&mut window);
}

#[test]
fn malformed_conflict_markers_are_reported_not_panicking() {
    let inputs = [
        "<<<<<<< HEAD\nours\n",                                   // unterminated
        "<<<<<<< HEAD\na\n<<<<<<< nested\nb\n=======\nc\n>>>>>>> x\n", // nested start
        "=======\n>>>>>>> stray\n",                              // stray markers
        "<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> b\r\n", // CRLF ok
        "",
    ];
    let results: Vec<_> = inputs.iter().map(|i| parse_merge_conflicts(i)).collect();
    assert!(!results[0].errors.is_empty());
    assert!(!results[1].errors.is_empty());
    assert!(!results[2].errors.is_empty());
    assert_eq!(results[3].regions.len(), 1);
    assert_eq!(results[3].line_ending, "\r\n");
    assert_eq!(results[3].regions[0].incoming_text.trim_end(), "theirs");
    assert!(results[4].regions.is_empty() && results[4].errors.is_empty());
}

#[test]
fn failing_and_missing_task_commands_report_status() {
    let ws = TempWorkspace::new("p11_task_fail");
    let cfg = parse_tasks_json(
        r#"{"version":"2.0.0","tasks":[
            {"label":"fails","type":"shell","command":"exit 3"},
            {"label":"missing","type":"process","command":"rustcode-definitely-missing-binary"}
        ]}"#,
    )
    .unwrap();
    let mut runner = TaskRunner::default();
    runner.set_tasks_config(cfg, Some(ws.path().to_path_buf()));
    let ctx = TaskVariableContext::new(ws.path());
    let (run, _) = runner.start_task("fails", &ctx).unwrap();
    let snap = runner.wait_for_run(&run, Duration::from_secs(10)).unwrap();
    assert_eq!(snap.status, TaskRunStatus::Failed);
    assert_eq!(snap.exit_code, Some(3));
    assert!(runner.start_task("missing", &ctx).is_err() || {
        let (run, _) = runner.start_task("missing", &ctx).unwrap();
        runner.wait_for_run(&run, Duration::from_secs(10)).unwrap().status == TaskRunStatus::Failed
    });
    assert!(runner.start_task("no-such-label", &ctx).is_err());
}

#[test]
fn locale_resolution_precedence_and_corrupt_argv_json() {
    use rustcode_platform::i18n::{locale_fallback_chain, read_argv_locale, resolve_locale_with_sources};
    let ws = TempWorkspace::new("p11_locale");
    let argv = ws.write_file("argv.json", "{ // comment\n \"locale\": \"de\" }");
    assert_eq!(read_argv_locale(&argv).as_deref(), Some("de"));
    let corrupt = ws.write_file("bad.json", "{ not json");
    assert_eq!(read_argv_locale(&corrupt), None);
    assert_eq!(
        resolve_locale_with_sources(Some("fr"), Some(&argv), Some("ja")),
        "fr"
    );
    assert_eq!(resolve_locale_with_sources(None, Some(&argv), Some("ja")), "de");
    assert_eq!(resolve_locale_with_sources(None, Some(&corrupt), Some("ja")), "ja");
    assert_eq!(resolve_locale_with_sources(None, None, None), "en");
    assert_eq!(locale_fallback_chain("zh-TW"), vec!["zh-tw", "zh", "en"]);
}
