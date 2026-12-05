//! Live Node subprocess RPC, VFS/content providers, webview views, log output channels,
//! SecretStorage isolation, tree checkbox/DnD, problem matchers, and profiler/watchdog tests.

use crate::common::TempDirGuard;
use rustcode_ext_host::provider::LanguageFeatureBridge;
use rustcode_ext_host::rpc::{RpcBridge, RpcMessage};
use rustcode_protocols::lsp::{DiagnosticSeverity, LspClientManager};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::test]
async fn test_compat_m1_1_live_node_subprocess_rpc_fs_and_commands() {
    use rustcode_ext_host::{NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat};
    use std::time::Duration;

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    // Declare TempDirGuard BEFORE NodeExtHostProcess so the child is killed/reaped before cleanup.
    let guard = TempDirGuard::new("rustcode_m1_1_live");
    let sandbox = guard.path().join("sandbox");
    let outside = guard.path().join("outside");
    std::fs::create_dir_all(&sandbox).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "secret").unwrap();

    let driver_path = guard.path().join("live_driver.js");
    let ext_host_dir = repo_root.join("ext-host-js");
    let vscode_idx = ext_host_dir.join("vscode-api/index.js");
    let fs_mod = ext_host_dir.join("node-compat/fs.js");
    let path_mod = ext_host_dir.join("node-compat/path.js");
    let rpc_mod = ext_host_dir.join("rpc-bridge.js");

    let driver_src = format!(
        r#"const vscode = require({vscode});
const nodeFs = require({fs});
const nodePath = require({path});
const rpc = require({rpc});
const rpcDriveMismatch = process.platform === 'win32'
  ? require(({rpc}).replace(/^[A-Za-z]:/, (m) => m.toLowerCase()))
  : rpc;
if (!rpcDriveMismatch.isLiveStdioMode()) {{
  throw new Error('Windows drive-letter case mismatch split rpc-bridge singleton');
}}

// Exercise console.log frame isolation while stdio transport is active
console.log('LIVE_DRIVER_BOOT_LOG');

vscode.commands.registerCommand('test.echo', (arg) => {{
  return {{ echoed: arg, sep: nodePath.sep }};
}});

vscode.commands.registerCommand('test.throwErr', () => {{
  const err = new Error('intentional js failure');
  err.code = 'E_JS_BOOM';
  throw err;
}});

vscode.commands.registerCommand('test.slowCommand', async () => {{
  await new Promise((r) => setTimeout(r, 250));
  return 'too-late';
}});

vscode.commands.registerCommand('test.fsRoundtrip', async () => {{
  const assert = (cond, msg) => {{
    if (!cond) throw new Error('JS assert failed: ' + msg);
  }};

  // 1. mkdir recursive firstCreated & existing -> undefined
  const first = await nodeFs.promises.mkdir('deep/sub', {{ recursive: true }});
  assert(typeof first === 'string' && first.endsWith('deep'), 'expected firstCreated ending in deep, got ' + first);
  const second = await nodeFs.promises.mkdir('deep/sub', {{ recursive: true }});
  assert(second === undefined, 'existing recursive mkdir must return undefined, got ' + second);
  const single = await nodeFs.promises.mkdir('single');
  assert(single === undefined, 'non-recursive mkdir must return undefined');

  // 2. writeFile / readFile encodings + Buffer with non-zero byteOffset + Uint8Array
  await nodeFs.promises.writeFile('deep/sub/utf8.txt', 'hello-m1.1', 'utf8');
  assert((await nodeFs.promises.readFile('deep/sub/utf8.txt', 'utf8')) === 'hello-m1.1', 'utf8 read mismatch');

  const b64 = Buffer.from('binary-payload').toString('base64');
  await nodeFs.promises.writeFile('deep/sub/b64.bin', b64, 'base64');
  assert((await nodeFs.promises.readFile('deep/sub/b64.bin', 'base64')) === b64, 'base64 mismatch');
  assert((await nodeFs.promises.readFile('deep/sub/b64.bin', 'hex')) === Buffer.from('binary-payload').toString('hex'), 'hex mismatch');

  const sliced = Buffer.from([10, 20, 30, 40, 50]).subarray(1, 4);
  await nodeFs.promises.writeFile('deep/sub/slice.bin', sliced);
  const readBytes = await nodeFs.promises.readFile('deep/sub/slice.bin', null);
  assert(readBytes instanceof Uint8Array && Array.from(readBytes).join(',') === '20,30,40', 'sliced Buffer roundtrip failed');

  // 3. readdir withFileTypes -> Dirent
  const dirents = await nodeFs.promises.readdir('deep', {{ withFileTypes: true }});
  assert(dirents.length === 1 && dirents[0] instanceof nodeFs.Dirent, 'expected Dirent');
  assert(dirents[0].name === 'sub' && dirents[0].isDirectory() && !dirents[0].isFile(), 'Dirent directory check failed');

  // 4. stat, access, copyFile (+ COPYFILE_EXCL -> EEXIST), rename, unlink
  const st = await nodeFs.promises.stat('deep/sub/utf8.txt');
  assert(st.isFile() && !st.isDirectory() && st.size === 10, 'stat mismatch');
  await nodeFs.promises.access('deep/sub/utf8.txt', nodeFs.constants.R_OK);
  await nodeFs.promises.copyFile('deep/sub/utf8.txt', 'deep/sub/copy.txt', nodeFs.constants.COPYFILE_EXCL);

  let copyExclCode = null;
  try {{
    await nodeFs.promises.copyFile('deep/sub/utf8.txt', 'deep/sub/copy.txt', nodeFs.constants.COPYFILE_EXCL);
  }} catch (e) {{
    copyExclCode = e.code;
  }}
  assert(copyExclCode === 'EEXIST', 'expected EEXIST on COPYFILE_EXCL, got ' + copyExclCode);

  await nodeFs.promises.rename('deep/sub/copy.txt', 'deep/sub/renamed.txt');
  assert((await nodeFs.promises.readFile('deep/sub/renamed.txt', 'utf8')) === 'hello-m1.1', 'renamed file read failed');
  await nodeFs.promises.unlink('deep/sub/renamed.txt');

  // 5. rm EISDIR without recursive, recursive removal, force on missing, sandbox escape -> EACCES
  let rmDirCode = null;
  try {{
    await nodeFs.promises.rm('deep/sub');
  }} catch (e) {{
    rmDirCode = e.code;
  }}
  assert(rmDirCode === 'EISDIR', 'expected EISDIR on non-recursive rm dir, got ' + rmDirCode);

  await nodeFs.promises.rm('deep', {{ recursive: true }});
  await nodeFs.promises.rm('does-not-exist', {{ force: true }});

  let rmEscCode = null;
  try {{
    await nodeFs.promises.rm('../outside/secret.txt', {{ recursive: true, force: true }});
  }} catch (e) {{
    rmEscCode = e.code;
  }}
  assert(rmEscCode === 'EACCES', 'expected EACCES on sandbox escape rm, got ' + rmEscCode);

  // 6. Error propagation over live stdio: ENOENT, EACCES, ENOTDIR, METHOD_NOT_FOUND
  const expectErr = async (fn, expected) => {{
    let got = null;
    try {{
      await fn();
    }} catch (e) {{
      got = e.code;
    }}
    assert(got === expected, 'expected ' + expected + ', got ' + got);
  }};

  await expectErr(() => nodeFs.promises.readFile('missing.txt'), 'ENOENT');
  await expectErr(() => nodeFs.promises.readFile('../outside/secret.txt'), 'EACCES');
  await nodeFs.promises.writeFile('plain.txt', 'x');
  await expectErr(() => nodeFs.promises.readdir('plain.txt'), 'ENOTDIR');
  await expectErr(() => rpc.call('nonexistent.namespaceMethod', {{}}), 'METHOD_NOT_FOUND');

  // 7. JS -> Rust builtin command execution over live stdio
  const rustOut = await vscode.commands.executeCommand('rust.liveSum', 19, 23);
  assert(rustOut && rustOut.sum === 42, 'JS -> Rust command failed: ' + JSON.stringify(rustOut));

  return {{ allPassed: true }};
}});
"#,
        vscode = serde_json::to_string(&vscode_idx.to_string_lossy().into_owned()).unwrap(),
        fs = serde_json::to_string(&fs_mod.to_string_lossy().into_owned()).unwrap(),
        path = serde_json::to_string(&path_mod.to_string_lossy().into_owned()).unwrap(),
        rpc = serde_json::to_string(&rpc_mod.to_string_lossy().into_owned()).unwrap(),
    );
    std::fs::write(&driver_path, driver_src).unwrap();

    let fs_svc = Arc::new(rustcode_platform::FileSystemService::new());
    let fs_events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let fs_events_clone = Arc::clone(&fs_events);
    let _sub = fs_svc.on_did_change.event().attach(move |ev| {
        fs_events_clone.lock().push(ev.clone());
    });

    let cmd_reg = rustcode_platform::CommandRegistry::new();
    let _sum_disp = cmd_reg.register("rust.liveSum", |args| {
        let arr = args
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let a = arr.first().and_then(|v| v.as_i64()).unwrap_or(0);
        let b = arr.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(json!({ "sum": a + b }))
    });

    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(registry, rpc.clone(), lsp)
            .with_file_system_service(fs_svc)
            .with_command_registry(cmd_reg)
            .with_fs_root(&sandbox),
    );

    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![driver_path.to_string_lossy().into_owned()],
            cwd: Some(repo_root),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("Failed to spawn Node.js extension host");

    // 1. Live extHost.ping over stdio
    let ping = rpc
        .request("extHost.ping", json!({ "hello": "world" }), Duration::from_secs(5))
        .await
        .expect("extHost.ping failed");
    assert_eq!(ping["pong"], json!(true));
    assert_eq!(ping["echo"]["hello"], json!("world"));

    // 2. Wait briefly for driver to finish registering commands via live RPC
    let mut registered = false;
    for _ in 0..50 {
        if bridge.command_registry().has_command("test.fsRoundtrip") {
            registered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(registered, "Driver failed to register commands in time; stderr={:?}", proc.stderr_tail());

    // 3. Bidirectional Rust -> JS commands.executeCommand (success & error)
    let echo_res = rpc
        .request(
            "commands.executeCommand",
            json!({ "command": "test.echo", "args": ["live-m1.1"] }),
            Duration::from_secs(5),
        )
        .await
        .expect("test.echo failed");
    assert_eq!(echo_res["echoed"], json!("live-m1.1"));

    let boom_err = rpc
        .request(
            "commands.executeCommand",
            json!({ "command": "test.throwErr", "args": [] }),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
    assert!(boom_err.contains("E_JS_BOOM"), "Expected E_JS_BOOM, got {}", boom_err);

    // 4. Full live FS roundtrip & error propagation suite driven from JS
    let fs_res = rpc
        .request(
            "commands.executeCommand",
            json!({ "command": "test.fsRoundtrip", "args": [] }),
            Duration::from_secs(10),
        )
        .await
        .expect("test.fsRoundtrip failed");
    assert_eq!(fs_res["allPassed"], json!(true));
    assert!(!fs_events.lock().is_empty(), "Expected FileSystemService change events");

    // 5. Timeout cleanup leaves pending_count() == 0
    let pending_before = rpc.pending_count();
    assert_eq!(pending_before, 0);
    let timeout_err = rpc
        .request(
            "commands.executeCommand",
            json!({ "command": "test.slowCommand", "args": [] }),
            Duration::from_millis(15),
        )
        .await
        .unwrap_err();
    assert!(
        timeout_err.contains("timed out"),
        "expected timeout error, got {}",
        timeout_err
    );
    assert_eq!(rpc.pending_count(), 0);

    // 6. Verify console.log was routed to stderr without breaking stdio framing
    assert!(
        proc.stderr_tail().iter().any(|l| l.contains("LIVE_DRIVER_BOOT_LOG")),
        "Expected console.log on stderr_tail, got {:?}",
        proc.stderr_tail()
    );

    // 7. Clean shutdown
    let _status = proc.shutdown().await.expect("shutdown failed");
    assert!(!proc.is_running());
    drop(proc);
}

#[tokio::test]
async fn test_compat_m1_2_live_fixture_extensions_end_to_end() {
    use parking_lot::RwLock;
    use rustcode_ext_host::{
        ExtensionLoader, ExtPromptKind, NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat,
    };
    use std::time::Duration;

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    // Declare TempDirGuard BEFORE NodeExtHostProcess so proc is shut down and dropped first.
    let guard = TempDirGuard::new("rustcode_m1_2_live_fixtures");
    let workspace_dir = guard.path().join("workspace");
    let probe_ext_dir = guard.path().join("probe_ext");
    let app_root_dir = guard.path().join("app_root");
    std::fs::create_dir_all(workspace_dir.join("src")).unwrap();
    std::fs::create_dir_all(&probe_ext_dir).unwrap();
    std::fs::create_dir_all(&app_root_dir).unwrap();

    let crlf_file = workspace_dir.join("src").join("crlf.rs");
    std::fs::write(&crlf_file, "alpha\r\nbeta\r\ngamma").unwrap();

    std::fs::write(
        probe_ext_dir.join("package.json"),
        r#"{
            "name": "probe-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "main": "./extension.js",
            "activationEvents": ["*"]
        }"#,
    )
    .unwrap();

    let probe_js = r#"const vscode = require('vscode');

exports.activate = function(context) {
  let lastConfigEvent = null;
  const docEvents = [];

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((e) => {
      lastConfigEvent = {
        affectsTabSize: e.affectsConfiguration('editor.tabSize'),
        affectsEditor: e.affectsConfiguration('editor'),
        affectsFiles: e.affectsConfiguration('files.autoSave'),
        tabSize: vscode.workspace.getConfiguration('editor').get('tabSize'),
      };
    }),
    vscode.workspace.onDidOpenTextDocument((doc) => docEvents.push('open:' + doc.languageId)),
    vscode.workspace.onDidChangeTextDocument((e) => docEvents.push('change:' + e.document.version)),
    vscode.workspace.onDidSaveTextDocument((doc) => docEvents.push('save:' + doc.isDirty)),
    vscode.commands.registerCommand('probe.runAll', async (crlfUri) => {
      const assert = (cond, msg) => {
        if (!cond) throw new Error('Probe assert failed: ' + msg);
      };

      // 1. Env & clipboard & openExternal
      await vscode.env.refresh();
      assert(vscode.env.uriScheme === 'rustcode', 'uriScheme');
      assert(vscode.env.appHost === 'desktop', 'appHost');
      assert(vscode.env.uiKind === vscode.UIKind.Desktop, 'uiKind');
      assert(typeof vscode.env.shell === 'string' && vscode.env.shell.length > 0, 'shell');
      await vscode.env.clipboard.writeText('m12-clip');
      assert((await vscode.env.clipboard.readText()) === 'm12-clip', 'clipboard roundtrip');
      assert((await vscode.env.openExternal('https://rustcode.dev')) === true, 'openExternal valid');
      assert((await vscode.env.openExternal('javascript:alert(1)')) === false, 'openExternal invalid');

      // 2. Bidirectional commands
      const mulRes = await vscode.commands.executeCommand('rust.liveMul', 6, 7);
      assert(mulRes && mulRes.product === 42, 'JS->Rust command failed');

      // 3. Prompts: QuickPick + cancelled -> undefined + InputBox
      const picked = await vscode.window.showQuickPick(['First', 'Second'], { placeHolder: 'pick' });
      assert(picked === 'Second', 'expected Second from responder, got ' + picked);
      const cancelledPick = await vscode.window.showQuickPick(['Only'], { placeHolder: 'cancel-me' });
      assert(cancelledPick === undefined, 'expected undefined on cancelled QuickPick, got ' + cancelledPick);
      const inputVal = await vscode.window.showInputBox({ prompt: 'enter-val' });
      assert(inputVal === 'typed-m12', 'expected typed-m12, got ' + inputVal);

      // 4. Workspace folders, findFiles, CRLF TextDocumentProxy, showTextDocument
      assert(vscode.workspace.workspaceFolders.length === 1, 'expected 1 workspace folder');
      const found = await vscode.workspace.findFiles('**/*.rs');
      assert(found.length === 1, 'findFiles expected 1 rs file, got ' + found.length);

      const doc = await vscode.workspace.openTextDocument(vscode.Uri.parse(crlfUri));
      assert(doc.eol === vscode.EndOfLine.CRLF, 'expected CRLF eol');
      assert(doc.lineCount === 3, 'expected 3 lines');
      assert(doc.getText(new vscode.Range(0, 0, 0, 99)) === 'alpha', 'CRLF line 0 slice leaked CR');
      assert(doc.getText(new vscode.Range(0, 2, 1, 2)) === 'pha\r\nbe', 'CRLF cross-line slice mismatch');
      const editor = await vscode.window.showTextDocument(doc, vscode.ViewColumn.One);
      assert(editor && editor.document.uri.toString() === doc.uri.toString(), 'showTextDocument failed');
      assert(vscode.window.activeTextEditor !== undefined, 'activeTextEditor missing');

      return {
        appRoot: vscode.env.appRoot,
        lastConfigEvent,
        docEvents,
        activeUri: vscode.window.activeTextEditor.document.uri.toString(),
      };
    }),
    vscode.commands.registerCommand('probe.getConfigState', () => lastConfigEvent),
  );

  return { ready: true };
};
"#;
    std::fs::write(probe_ext_dir.join("extension.js"), probe_js).unwrap();

    // Load all 4 extensions into shared ExtensionLoader
    let mut loader = ExtensionLoader::new();
    loader
        .load_from_dir(repo_root.join("resources/sample-extensions/hello-world"))
        .unwrap();
    loader
        .load_from_dir(repo_root.join("crates/rustcode-ext-host/tests/fixtures/extensions/theme_ext"))
        .unwrap();
    loader
        .load_from_dir(repo_root.join("crates/rustcode-ext-host/tests/fixtures/extensions/treeview_ext"))
        .unwrap();
    loader.load_from_dir(&probe_ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));

    let cs = rustcode_platform::ConfigurationService::new();
    let cmd_reg = rustcode_platform::CommandRegistry::new();
    let _mul_disp = cmd_reg.register("rust.liveMul", |args| {
        let arr = args.and_then(|v| v.as_array().cloned()).unwrap_or_default();
        let a = arr.first().and_then(|v| v.as_i64()).unwrap_or(0);
        let b = arr.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(json!({ "product": a * b }))
    });

    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(shared_loader.clone())
            .with_configuration_service(cs.clone())
            .with_command_registry(cmd_reg)
            .with_fs_root(&workspace_dir)
            .with_app_root(&app_root_dir),
    );
    bridge.add_workspace_folder(&workspace_dir, Some("LiveWs"));

    bridge
        .window_manager()
        .set_prompt_responder(|prompt| match &prompt.kind {
            ExtPromptKind::QuickPick { place_holder, .. } => {
                if place_holder.as_deref() == Some("cancel-me") {
                    None
                } else {
                    Some(json!("Second"))
                }
            }
            ExtPromptKind::InputBox { .. } => Some(json!("typed-m12")),
        });

    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![],
            cwd: Some(repo_root.clone()),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("Failed to spawn Node.js extension host");

    // Ping transport
    let ping = bridge
        .rpc_bridge()
        .request("extHost.ping", json!({ "m": "1.2" }), Duration::from_secs(5))
        .await
        .expect("extHost.ping failed");
    assert_eq!(ping["pong"], json!(true));

    // 1. Activate declarative theme_ext (no main)
    let theme_snap = bridge.activate_extension("theme-oceanic").await.unwrap();
    assert_eq!(theme_snap.id, "rustcode.theme-oceanic");
    assert!(shared_loader.read().is_activated("rustcode.theme-oceanic"));
    assert!(shared_loader.read().is_activated("THEME-OCEANIC"));

    // 2. Activate unmodified sample hello-world via short manifest name case-insensitively
    let hello_snap = bridge.activate_extension("SAMPLE-HELLO-WORLD").await.unwrap();
    assert_eq!(hello_snap.id, "rustcode.sample-hello-world");
    assert!(shared_loader.read().is_activated("rustcode.sample-hello-world"));
    for _ in 0..50 {
        if bridge.command_registry().has_command("sample.helloWorld") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(bridge.command_registry().has_command("sample.helloWorld"));
    let _hello_out = bridge
        .request_execute_command("sample.helloWorld", vec![])
        .await
        .expect("sample.helloWorld execution failed");
    let mut notif_seen = false;
    for _ in 0..50 {
        if bridge
            .window_manager()
            .list_notifications()
            .iter()
            .any(|n| n.message == "Hello World from RustCode Extension Host!")
        {
            notif_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(notif_seen, "hello-world notification not observed in ExtHostWindowManager");

    // 3. Activate treeview_ext and test synthetic handles + children + onDidChangeTreeData
    bridge
        .activate_extension("rustcode.project-outline-ext")
        .await
        .unwrap();
    for _ in 0..50 {
        if bridge
            .provider_registry()
            .has_provider_with_id(rustcode_ext_host::ProviderType::TreeData, "projectOutlineView")
            && bridge.command_registry().has_command("projectOutline.refresh")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let root_items = bridge
        .request_tree_children_result("projectOutlineView", None)
        .await
        .expect("request_tree_children_result failed");
    assert_eq!(root_items.len(), 2);
    assert_eq!(root_items[0].label, "src");
    let src_id = root_items[0]
        .id
        .as_deref()
        .expect("TreeItem without explicit id must receive synthetic handle");
    assert!(src_id.starts_with("__rustcode_tree_projectOutlineView_"));
    assert_eq!(root_items[1].id.as_deref(), Some("explicit_cargo_toml"));

    let child_items = bridge
        .request_tree_children_result("projectOutlineView", Some(src_id))
        .await
        .expect("request_tree_children_result for synthetic handle failed");
    assert_eq!(child_items.len(), 2);
    assert_eq!(child_items[0].label, "main.rs");
    assert!(child_items[0].resource_uri.is_some());
    assert_eq!(child_items[1].id.as_deref(), Some("explicit_lib_rs"));

    let rev_before = bridge.provider_registry().tree_refresh_revision();
    let refresh_res = bridge
        .request_execute_command("projectOutline.refresh", vec![])
        .await
        .expect("projectOutline.refresh failed");
    assert_eq!(refresh_res["refreshed"], json!(true));
    let mut tree_refreshed = false;
    for _ in 0..50 {
        if bridge.provider_registry().tree_refresh_revision() > rev_before {
            tree_refreshed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(tree_refreshed, "treeView.onDidChangeTreeData did not increment tree_refresh_revision");

    // 4. Activate probe_ext, push initial state + update config, and run full live probe
    bridge.activate_extension("probe-ext").await.unwrap();
    for _ in 0..50 {
        if bridge.command_registry().has_command("probe.runAll")
            && bridge.command_registry().has_command("probe.getConfigState")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    bridge.push_initial_state();
    cs.update(
        "editor.tabSize",
        json!(6),
        rustcode_platform::ConfigurationTarget::Workspace,
    )
    .unwrap();

    let crlf_uri = rustcode_platform::path_to_file_uri(&crlf_file);
    let probe_res = bridge
        .request_execute_command_with_timeout(
            "probe.runAll",
            vec![json!(crlf_uri)],
            Duration::from_secs(5),
        )
        .await
        .expect("probe.runAll failed");

    let expected_app_root = rustcode_platform::strip_windows_verbatim_prefix(app_root_dir.clone())
        .to_string_lossy()
        .into_owned();
    assert_eq!(probe_res["appRoot"], json!(expected_app_root));
    assert_eq!(
        bridge.env_manager().opened_external_uris(),
        vec!["https://rustcode.dev".to_string()]
    );
    assert_eq!(probe_res["lastConfigEvent"]["affectsTabSize"], json!(true));
    assert_eq!(probe_res["lastConfigEvent"]["affectsEditor"], json!(true));
    assert_eq!(probe_res["lastConfigEvent"]["affectsFiles"], json!(false));
    assert_eq!(probe_res["lastConfigEvent"]["tabSize"], json!(6));
    assert!(!bridge.take_pending_show_document_requests().is_empty());

    // Shutdown & drop NodeExtHostProcess BEFORE TempDirGuard drops
    let _status = proc.shutdown().await.expect("shutdown failed");
    assert!(!proc.is_running());
    drop(proc);
}

#[tokio::test]
async fn test_compat_m1_2_iteration2_live_stdio_and_edge_cases() {
    use parking_lot::RwLock;
    use rustcode_ext_host::{
        ExtensionLoader, NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat,
    };
    use std::time::Duration;

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let guard = TempDirGuard::new("rustcode_m1_2_iter2_live");
    let folder_a = guard.path().join("folder_a");
    let folder_b = guard.path().join("folder_b");
    let ext_dir = guard.path().join("iter2_ext");
    std::fs::create_dir_all(folder_a.join("src")).unwrap();
    std::fs::create_dir_all(folder_b.join("src")).unwrap();
    std::fs::create_dir_all(&ext_dir).unwrap();

    let target_file = folder_a.join("src").join("main.rs");
    std::fs::write(&target_file, "fn init() {}\r\n").unwrap();
    let file_b = folder_b.join("src").join("lib.rs");
    std::fs::write(&file_b, "pub fn b() {}\r\n").unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "iter2-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "main": "./extension.js",
            "activationEvents": ["*"]
        }"#,
    )
    .unwrap();

    let commands_js_path = repo_root
        .join("ext-host-js")
        .join("vscode-api")
        .join("commands.js")
        .to_string_lossy()
        .replace('\\', "/");

    let ext_js = format!(
        r#"const vscode = require('vscode');

exports.activate = function(context) {{
  const configEvents = [];
  const hybridNode = {{ name: 'hybrid' }};
  const treeEmitter = new vscode.EventEmitter();

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((e) => {{
      configEvents.push(e);
    }}),
    vscode.window.registerTreeDataProvider('iter2.hybridTree', {{
      onDidChangeTreeData: treeEmitter.event,
      getChildren(el) {{
        return el ? [] : [hybridNode];
      }},
      getTreeItem(el) {{
        const ti = new vscode.TreeItem(el.name);
        ti.id = 'hybrid_treeitem_id';
        return ti;
      }},
    }}),
    vscode.commands.registerCommand('iter2.fireHybridTreeRefresh', () => {{
      treeEmitter.fire(hybridNode);
      return true;
    }}),
    vscode.commands.registerCommand('iter2.verifyApplyEditSaveAllZeroSleep', async (targetUriStr) => {{
      const uri = vscode.Uri.parse(targetUriStr);
      const doc = await vscode.workspace.openTextDocument(uri);
      for (let i = 1; i <= 10; i++) {{
        const expected = 'fn iter_' + i + '() {{}}\r\n';
        const edit = new vscode.WorkspaceEdit();
        const fullRange = new vscode.Range(0, 0, doc.lineCount, 0);
        edit.replace(uri, fullRange, expected);
        const applied = await vscode.workspace.applyEdit(edit);
        if (!applied) throw new Error('applyEdit returned false at iter ' + i);
        // Zero sleep: doc.getText() and doc.isDirty MUST be immediately updated!
        if (doc.getText() !== expected) {{
          throw new Error('Stale doc.getText() immediately after applyEdit iter ' + i + ': ' + JSON.stringify(doc.getText()));
        }}
        if (doc.isDirty !== true) {{
          throw new Error('Stale doc.isDirty immediately after applyEdit iter ' + i);
        }}
        const saved = await vscode.workspace.saveAll(false);
        if (!saved) throw new Error('saveAll returned false at iter ' + i);
        if (doc.isDirty !== false) {{
          throw new Error('Stale doc.isDirty immediately after saveAll iter ' + i);
        }}
      }}
      return {{ ok: true, finalText: doc.getText(), isDirty: doc.isDirty }};
    }}),
    vscode.commands.registerCommand('iter2.verifyZeroArgOpenAndFindFiles', async () => {{
      const untitledDoc = await vscode.workspace.openTextDocument();
      const zeroFiles = await vscode.workspace.findFiles('**/*.rs', null, 0);
      return {{
        isUntitled: untitledDoc.isUntitled,
        scheme: untitledDoc.uri.scheme,
        zeroFilesLen: zeroFiles.length,
      }};
    }}),
    vscode.commands.registerCommand('iter2.checkConfigEvents', (folderAFileUri, folderBFileUri) => {{
      const aUri = vscode.Uri.parse(folderAFileUri);
      const bUri = vscode.Uri.parse(folderBFileUri);
      return configEvents.map((e) => ({{
        aTabSize: e.affectsConfiguration('editor.tabSize', aUri),
        bTabSize: e.affectsConfiguration('editor.tabSize', bUri),
        aFiles: e.affectsConfiguration('files.autoSave', aUri),
      }}));
    }}),
    vscode.commands.registerCommand('iter2.setupSplitCommandDisposal', () => {{
      const commandsPath = {commands_path_json};
      const resolved = require.resolve(commandsPath);
      const sharedFn = () => 'same-fn-v1';
      const dSame1 = vscode.commands.registerCommand('iter2.sameFnCmd', sharedFn);
      const dSame2 = vscode.commands.registerCommand('iter2.sameFnCmd', sharedFn);
      dSame1.dispose();

      // Simulate split module cache (e.g. Windows drive-letter casing difference)
      const dOld = vscode.commands.registerCommand('iter2.splitCmd', () => 'from-old');
      delete require.cache[resolved];
      const commandsAlt = require(commandsPath);
      commandsAlt.registerCommand('iter2.splitCmd', () => 'from-split-new');
      dOld.dispose();
      return true;
    }})
  );
}};
"#,
        commands_path_json = serde_json::to_string(&commands_js_path).unwrap()
    );
    std::fs::write(ext_dir.join("extension.js"), ext_js).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));
    let cs = rustcode_platform::ConfigurationService::new();

    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(shared_loader)
            .with_configuration_service(cs.clone())
            .with_fs_root(guard.path()),
    );
    bridge.add_workspace_folder(&folder_a, Some("FolderA"));
    bridge.add_workspace_folder(&folder_b, Some("FolderB"));

    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![],
            cwd: Some(repo_root),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("Failed to spawn Node.js extension host");

    bridge.activate_extension("rustcode.iter2-ext").await.unwrap();
    for _ in 0..50 {
        if bridge
            .command_registry()
            .has_command("iter2.verifyApplyEditSaveAllZeroSleep")
            && bridge
                .provider_registry()
                .has_provider_with_id(rustcode_ext_host::ProviderType::TreeData, "iter2.hybridTree")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 1. Live stdio notification-before-response ordering (zero sleep!)
    let target_uri = rustcode_platform::path_to_file_uri(&target_file);
    let edit_res = bridge
        .request_execute_command_with_timeout(
            "iter2.verifyApplyEditSaveAllZeroSleep",
            vec![json!(target_uri)],
            Duration::from_secs(5),
        )
        .await
        .expect("iter2.verifyApplyEditSaveAllZeroSleep failed");
    assert_eq!(edit_res["ok"], json!(true));
    assert_eq!(edit_res["finalText"], json!("fn iter_10() {}\r\n"));
    assert_eq!(edit_res["isDirty"], json!(false));

    // 2. Zero-arg openTextDocument() + findFiles(maxResults: 0)
    let misc_res = bridge
        .request_execute_command("iter2.verifyZeroArgOpenAndFindFiles", vec![])
        .await
        .expect("iter2.verifyZeroArgOpenAndFindFiles failed");
    assert_eq!(misc_res["isUntitled"], json!(true));
    assert_eq!(misc_res["scheme"], json!("untitled"));
    assert_eq!(misc_res["zeroFilesLen"], json!(0));

    // 3. TreeDataProvider onDidChangeTreeData(el) when .id is on TreeItem
    let root_items = bridge
        .request_tree_children_result("iter2.hybridTree", None)
        .await
        .expect("hybridTree getChildren failed");
    assert_eq!(root_items.len(), 1);
    assert_eq!(root_items[0].id.as_deref(), Some("hybrid_treeitem_id"));
    let _ = bridge.provider_registry().take_pending_tree_refreshes();
    bridge
        .request_execute_command("iter2.fireHybridTreeRefresh", vec![])
        .await
        .unwrap();
    let mut observed_hybrid_refresh = Vec::new();
    for _ in 0..50 {
        let refreshes = bridge.provider_registry().take_pending_tree_refreshes();
        if !refreshes.is_empty() {
            observed_hybrid_refresh = refreshes;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(observed_hybrid_refresh.len(), 1);
    assert_eq!(
        observed_hybrid_refresh[0].element_ids,
        vec!["hybrid_treeitem_id".to_string()]
    );

    // 4. ConfigurationChangeEvent.affectsConfiguration(section, scope)
    cs.update(
        "editor.tabSize",
        json!(2),
        rustcode_platform::ConfigurationTarget::WorkspaceFolder(folder_a.clone()),
    )
    .unwrap();
    cs.update(
        "editor.tabSize",
        json!(8),
        rustcode_platform::ConfigurationTarget::Workspace,
    )
    .unwrap();
    let uri_a = rustcode_platform::path_to_file_uri(&target_file);
    let uri_b = rustcode_platform::path_to_file_uri(&file_b);
    let mut cfg_res = serde_json::Value::Null;
    for _ in 0..50 {
        let r = bridge
            .request_execute_command(
                "iter2.checkConfigEvents",
                vec![json!(uri_a), json!(uri_b)],
            )
            .await
            .unwrap();
        if r.as_array().is_some_and(|arr| arr.len() >= 2) {
            cfg_res = r;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let arr = cfg_res.as_array().expect("expected 2 config events");
    assert_eq!(arr[0]["aTabSize"], json!(true));
    assert_eq!(arr[0]["bTabSize"], json!(false));
    assert_eq!(arr[0]["aFiles"], json!(false));
    assert_eq!(arr[1]["aTabSize"], json!(true));
    assert_eq!(arr[1]["bTabSize"], json!(true));

    // 5. Out-of-order command disposal across same-fn-ref & split module instances
    bridge
        .request_execute_command("iter2.setupSplitCommandDisposal", vec![])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        bridge
            .request_execute_command("iter2.sameFnCmd", vec![])
            .await
            .unwrap(),
        json!("same-fn-v1")
    );
    assert_eq!(
        bridge
            .request_execute_command("iter2.splitCmd", vec![])
            .await
            .unwrap(),
        json!("from-split-new")
    );

    let _status = proc.shutdown().await.expect("shutdown failed");
    assert!(!proc.is_running());
    drop(proc);
}

#[tokio::test]
async fn test_compat_m1_2_iteration3_live_stdio_edge_cases() {
    use parking_lot::RwLock;
    use rustcode_ext_host::{
        ExtensionLoader, NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat,
    };
    use std::time::Duration;

    let guard = TempDirGuard::new("rustcode_m1_2_iter3");
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let ext_dir = guard.path().join("ext");
    let root_a = guard.path().join("ws").join("RootA");
    let root_b = guard.path().join("ws").join("RootB");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();

    let file_a = root_a.join("a.rs");
    let file_b = root_b.join("b.rs");
    std::fs::write(&file_a, "fn a() {}\r\n").unwrap();
    std::fs::write(&file_b, "fn b() {}\r\n").unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "iter3-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "main": "./extension.js",
            "activationEvents": ["*"]
        }"#,
    )
    .unwrap();

    let commands_js_path = repo_root
        .join("ext-host-js")
        .join("vscode-api")
        .join("commands.js")
        .to_string_lossy()
        .replace('\\', "/");
    let ext_js = format!(
        r#"const vscode = require('vscode');

exports.activate = function(context) {{
  const cfgEvents = [];
  let splitLowerCmds = null;
  let splitD1 = null;

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((e) => {{
      cfgEvents.push(e);
    }}),
    vscode.commands.registerCommand('iter3.updateFolderTabSize', async () => {{
      const wfA = vscode.workspace.workspaceFolders[0];
      const cfg = vscode.workspace.getConfiguration('editor', wfA.uri);
      await cfg.update('tabSize', 6, vscode.ConfigurationTarget.WorkspaceFolder);
      return {{
        wfUriJson: wfA.uri.toJSON(),
        refreshedTabSize: cfg.get('tabSize'),
      }};
    }}),
    vscode.commands.registerCommand('iter3.verifyNonAuthorityUris', async () => {{
      const u1 = vscode.Uri.parse('untitled:Untitled-1').toString();
      const u2 = vscode.Uri.parse('mailto:user@example.com').toString();
      const opened = await vscode.env.openExternal(vscode.Uri.parse('mailto:user@example.com'));
      return {{ u1, u2, opened }};
    }}),
    vscode.commands.registerCommand('iter3.reverseSplitCommands', async () => {{
      const commandsPath = {commands_path_json};
      const resolved = require.resolve(commandsPath);
      splitLowerCmds = require(commandsPath);
      splitD1 = splitLowerCmds.registerCommand('iter3.liveReverseSplit', () => 'stale_lower');
      delete require.cache[resolved];
      const splitUpperCmds = require(commandsPath);
      const d2 = splitUpperCmds.registerCommand('iter3.liveReverseSplit', () => 'active_upper');
      d2.dispose();
      const inGetCommands = (await splitLowerCmds.getCommands(false)).includes('iter3.liveReverseSplit');
      let execCode = null;
      let execVal = null;
      try {{
        execVal = await splitLowerCmds.executeCommand('iter3.liveReverseSplit');
      }} catch (err) {{
        execCode = err && err.code;
      }}
      if (splitD1) splitD1.dispose();
      return {{ inGetCommands, execCode, execVal }};
    }}),
    vscode.commands.registerCommand('iter3.checkUntitledConfigEvent', () => {{
      return cfgEvents.map((e) => ({{
        untitledUri: e.affectsConfiguration('editor.tabSize', vscode.Uri.parse('untitled:Untitled-1')),
        fileAUri: e.affectsConfiguration('editor.tabSize', vscode.workspace.workspaceFolders[0].uri),
      }}));
    }}),
    vscode.commands.registerCommand('iter3.webviewPostMessageUnawaited', () => {{
      const panel = vscode.window.createWebviewPanel('iter3.wv', 'Iter3', vscode.ViewColumn.One);
      panel.webview.postMessage({{ hello: 'world' }});
      return true;
    }})
  );
}};
"#,
        commands_path_json = serde_json::to_string(&commands_js_path).unwrap(),
    );
    std::fs::write(ext_dir.join("extension.js"), ext_js).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));
    let cs = rustcode_platform::ConfigurationService::new();

    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(shared_loader)
            .with_configuration_service(cs.clone())
            .with_fs_root(guard.path()),
    );
    bridge.add_workspace_folder(&root_a, Some("RootA"));
    bridge.add_workspace_folder(&root_b, Some("RootB"));

    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![],
            cwd: Some(repo_root),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("Failed to spawn Node.js extension host");

    bridge.activate_extension("rustcode.iter3-ext").await.unwrap();
    for _ in 0..50 {
        if bridge
            .command_registry()
            .has_command("iter3.updateFolderTabSize")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Issue #1: JS calls workspace.getConfiguration('editor', wfA.uri).update('tabSize', 6, WorkspaceFolder)
    let upd_res = bridge
        .request_execute_command("iter3.updateFolderTabSize", vec![])
        .await
        .expect("iter3.updateFolderTabSize failed");
    assert_eq!(upd_res["refreshedTabSize"], json!(6));
    assert_eq!(
        cs.get_for_resource::<i64>("editor.tabSize", Some(&file_a)),
        Some(6),
        "ConfigurationService folder entry must match file_a"
    );
    assert_eq!(
        cs.get_for_resource::<i64>("editor.tabSize", Some(&file_b)),
        Some(4),
        "Sibling folder file_b must remain at default tabSize 4"
    );

    // Issue #5: Check untitled URI on folder-scoped config change event
    let cfg_ev_res = bridge
        .request_execute_command("iter3.checkUntitledConfigEvent", vec![])
        .await
        .expect("iter3.checkUntitledConfigEvent failed");
    let cfg_ev_arr = cfg_ev_res.as_array().expect("expected config event array");
    assert!(!cfg_ev_arr.is_empty());
    let last_ev = cfg_ev_arr.last().unwrap();
    assert_eq!(last_ev["untitledUri"], json!(false));
    assert_eq!(last_ev["fileAUri"], json!(true));

    // Issue #2: Non-authority Uri.toString() & env.openExternal(mailto:)
    let uri_res = bridge
        .request_execute_command("iter3.verifyNonAuthorityUris", vec![])
        .await
        .expect("iter3.verifyNonAuthorityUris failed");
    assert_eq!(uri_res["u1"], json!("untitled:Untitled-1"));
    assert_eq!(uri_res["u2"], json!("mailto:user@example.com"));
    assert_eq!(uri_res["opened"], json!(true));
    assert_eq!(
        bridge.env_manager().opened_external_uris(),
        vec!["mailto:user@example.com".to_string()]
    );

    // Issue #3: Reverse split command disposal (d2.dispose() leaves no stale localCommands fallback)
    let split_res = bridge
        .request_execute_command("iter3.reverseSplitCommands", vec![])
        .await
        .expect("iter3.reverseSplitCommands failed");
    assert_eq!(split_res["inGetCommands"], json!(false));
    assert_eq!(split_res["execVal"], serde_json::Value::Null);
    assert_eq!(
        split_res["execCode"],
        json!("COMMAND_NOT_FOUND"),
        "expected COMMAND_NOT_FOUND error from Rust, got {:?}",
        split_res
    );
    assert!(
        !bridge.is_js_command("iter3.liveReverseSplit"),
        "bridge.is_js_command must be false after d2.dispose()"
    );
    assert!(
        !bridge.command_registry().has_command("iter3.liveReverseSplit"),
        "command_registry must not retain iter3.liveReverseSplit after d2.dispose()"
    );
    let rust_exec_err = bridge
        .request_execute_command("iter3.liveReverseSplit", vec![])
        .await
        .unwrap_err();
    assert!(
        rust_exec_err.contains("not found"),
        "expected Rust command not found error, got {}",
        rust_exec_err
    );

    // Issue #4: webview.postMessage() unawaited right before shutdown
    bridge
        .request_execute_command("iter3.webviewPostMessageUnawaited", vec![])
        .await
        .expect("iter3.webviewPostMessageUnawaited failed");
    let status = proc.shutdown().await.expect("shutdown failed");
    assert!(!proc.is_running());
    assert!(
        status.is_some_and(|s| s.success()),
        "Node exited non-zero after unawaited webview.postMessage before shutdown: {:?}",
        status
    );
    assert!(
        proc.stderr_tail().is_empty(),
        "Unexpected stderr during clean shutdown: {:?}",
        proc.stderr_tail()
    );
    drop(proc);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_compat_m1_2_multithread_live_stdio_reverse_split_stress() {
    use parking_lot::RwLock;
    use rustcode_ext_host::{
        ExtensionLoader, NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat,
    };
    use std::time::Duration;

    let guard = TempDirGuard::new("rustcode_m1_2_iter4_mt_stress");
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let ext_dir = guard.path().join("ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "iter4-mt-stress-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "main": "./extension.js",
            "activationEvents": ["*"]
        }"#,
    )
    .unwrap();

    let commands_js_path = repo_root
        .join("ext-host-js")
        .join("vscode-api")
        .join("commands.js")
        .to_string_lossy()
        .replace('\\', "/");

    let ext_js = format!(
        r#"const vscode = require('vscode');

function loadSplitCommandModules(commandsPath) {{
  let lowerPath = commandsPath;
  let upperPath = commandsPath;
  if (process.platform === 'win32' && /^[a-zA-Z]:/.test(commandsPath)) {{
    lowerPath = commandsPath[0].toLowerCase() + commandsPath.slice(1);
    upperPath = commandsPath[0].toUpperCase() + commandsPath.slice(1);
  }}
  const lower = require(lowerPath);
  let upper = require(upperPath);
  if (lower === upper) {{
    const resolved = require.resolve(upperPath);
    delete require.cache[resolved];
    upper = require(upperPath);
  }}
  return {{ lower, upper, sameModule: lower === upper }};
}}

exports.activate = function(context) {{
  context.subscriptions.push(
    vscode.commands.registerCommand('stress.revSplitStep', async (cmdName, execFirst) => {{
      const {{ lower, upper, sameModule }} = loadSplitCommandModules({commands_path_json});
      const d1 = lower.registerCommand(cmdName, () => 'stale_lower');
      const d2 = upper.registerCommand(cmdName, () => 'active_upper');
      d2.dispose();

      let lowerErrCode = null;
      let lowerVal = null;
      let upperErrCode = null;
      let upperVal = null;
      let lowerInGet = null;
      let upperInGet = null;

      if (execFirst) {{
        try {{
          lowerVal = await lower.executeCommand(cmdName);
        }} catch (err) {{
          lowerErrCode = err && err.code;
        }}
        try {{
          upperVal = await upper.executeCommand(cmdName);
        }} catch (err) {{
          upperErrCode = err && err.code;
        }}
        lowerInGet = (await lower.getCommands(false)).includes(cmdName);
        upperInGet = (await upper.getCommands(false)).includes(cmdName);
      }} else {{
        lowerInGet = (await lower.getCommands(false)).includes(cmdName);
        upperInGet = (await upper.getCommands(false)).includes(cmdName);
        try {{
          lowerVal = await lower.executeCommand(cmdName);
        }} catch (err) {{
          lowerErrCode = err && err.code;
        }}
        try {{
          upperVal = await upper.executeCommand(cmdName);
        }} catch (err) {{
          upperErrCode = err && err.code;
        }}
      }}
      d1.dispose();
      return {{
        sameModule,
        lowerInGet,
        upperInGet,
        lowerErrCode,
        upperErrCode,
        lowerVal,
        upperVal,
      }};
    }}),
    vscode.commands.registerCommand('stress.singleModuleStep', async (cmdName) => {{
      const d = vscode.commands.registerCommand(cmdName, () => 'single_ok');
      const hasAfterReg = await vscode.commands.executeCommand('rust.hasCommand', cmdName);
      d.dispose();

      let execAfterDisposeCode = null;
      let execAfterDisposeVal = null;
      try {{
        execAfterDisposeVal = await vscode.commands.executeCommand(cmdName);
      }} catch (err) {{
        execAfterDisposeCode = err && err.code;
      }}
      const inGetAfterDispose = (await vscode.commands.getCommands(false)).includes(cmdName);
      return {{
        hasAfterReg,
        execAfterDisposeCode,
        execAfterDisposeVal,
        inGetAfterDispose,
      }};
    }}),
    vscode.commands.registerCommand('stress.staleTokenStep', async (cmdName) => {{
      const {{ lower, upper, sameModule }} = loadSplitCommandModules({commands_path_json});
      const d1 = lower.registerCommand(cmdName, () => 'stale_v1');
      const d2 = upper.registerCommand(cmdName, () => 'active_v2');
      d1.dispose();

      const lowerActiveVal = await lower.executeCommand(cmdName);
      const upperActiveVal = await upper.executeCommand(cmdName);
      const activeInGet = (await lower.getCommands(false)).includes(cmdName);

      d2.dispose();

      let lowerAfterDisposeCode = null;
      try {{
        await lower.executeCommand(cmdName);
      }} catch (err) {{
        lowerAfterDisposeCode = err && err.code;
      }}
      let upperAfterDisposeCode = null;
      try {{
        await upper.executeCommand(cmdName);
      }} catch (err) {{
        upperAfterDisposeCode = err && err.code;
      }}
      const afterDisposeInGet = (await upper.getCommands(false)).includes(cmdName);

      return {{
        sameModule,
        lowerActiveVal,
        upperActiveVal,
        activeInGet,
        lowerAfterDisposeCode,
        upperAfterDisposeCode,
        afterDisposeInGet,
      }};
    }})
  );
}};
"#,
        commands_path_json = serde_json::to_string(&commands_js_path).unwrap(),
    );
    std::fs::write(ext_dir.join("extension.js"), ext_js).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));
    let cmd_reg = rustcode_platform::CommandRegistry::new();
    let reg_for_has = cmd_reg.clone();
    let _has_cmd_disp = cmd_reg.register("rust.hasCommand", move |args| {
        let target = args
            .as_ref()
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
            .or_else(|| args.as_ref().and_then(|v| v.as_str()))
            .unwrap_or_default();
        Ok(json!(reg_for_has.has_command(target)))
    });
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(shared_loader)
            .with_command_registry(cmd_reg)
            .with_fs_root(guard.path()),
    );

    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![],
            cwd: Some(repo_root),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("Failed to spawn Node.js extension host");

    bridge
        .activate_extension("rustcode.iter4-mt-stress-ext")
        .await
        .unwrap();
    for _ in 0..50 {
        if bridge.command_registry().has_command("stress.revSplitStep")
            && bridge.command_registry().has_command("stress.singleModuleStep")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let cmd = "stress.liveRevSplitCmd";
    for iter in 0..40 {
        for exec_first in [true, false] {
            let res = bridge
                .request_execute_command("stress.revSplitStep", vec![json!(cmd), json!(exec_first)])
                .await
                .unwrap_or_else(|e| {
                    panic!(
                        "iter {} (exec_first={}) stress.revSplitStep failed: {}",
                        iter, exec_first, e
                    )
                });

            assert_eq!(
                res["sameModule"],
                json!(false),
                "iter {} (exec_first={}): expected split module instances, got {:?}",
                iter,
                exec_first,
                res
            );
            assert_eq!(
                res["lowerInGet"],
                json!(false),
                "iter {} (exec_first={}): lower getCommands must not include disposed cmd: {:?}",
                iter,
                exec_first,
                res
            );
            assert_eq!(
                res["upperInGet"],
                json!(false),
                "iter {} (exec_first={}): upper getCommands must not include disposed cmd: {:?}",
                iter,
                exec_first,
                res
            );
            assert_eq!(
                res["lowerErrCode"],
                json!("COMMAND_NOT_FOUND"),
                "iter {} (exec_first={}): lower executeCommand must return COMMAND_NOT_FOUND: {:?}",
                iter,
                exec_first,
                res
            );
            assert_eq!(
                res["upperErrCode"],
                json!("COMMAND_NOT_FOUND"),
                "iter {} (exec_first={}): upper executeCommand must return COMMAND_NOT_FOUND: {:?}",
                iter,
                exec_first,
                res
            );
            assert!(
                res["lowerVal"].is_null(),
                "iter {} (exec_first={}): lowerVal must be null: {:?}",
                iter,
                exec_first,
                res
            );
            assert!(
                res["upperVal"].is_null(),
                "iter {} (exec_first={}): upperVal must be null: {:?}",
                iter,
                exec_first,
                res
            );
            assert!(
                !bridge.is_js_command(cmd),
                "iter {} (exec_first={}): bridge.is_js_command must be false after d2.dispose()",
                iter,
                exec_first
            );
            assert!(
                !bridge.command_registry().has_command(cmd),
                "iter {} (exec_first={}): command_registry must not contain disposed command",
                iter,
                exec_first
            );
            let rust_err = bridge
                .request_execute_command(cmd, vec![])
                .await
                .unwrap_err();
            assert!(
                rust_err.contains("not found"),
                "iter {} (exec_first={}): expected Rust not found error, got {}",
                iter,
                exec_first,
                rust_err
            );
        }

        // Single-module 0ms immediate registerCommand -> rust.hasCommand -> dispose -> executeCommand
        let single_cmd = format!("stress.singleImmediate.{}", iter);
        let single_res = bridge
            .request_execute_command("stress.singleModuleStep", vec![json!(single_cmd)])
            .await
            .unwrap_or_else(|e| panic!("iter {} stress.singleModuleStep failed: {}", iter, e));
        assert_eq!(
            single_res["hasAfterReg"],
            json!(true),
            "iter {}: rust.hasCommand must observe 0ms-immediate registerCommand: {:?}",
            iter,
            single_res
        );
        assert_eq!(
            single_res["execAfterDisposeCode"],
            json!("COMMAND_NOT_FOUND"),
            "iter {}: 0ms-immediate executeCommand after dispose must return COMMAND_NOT_FOUND: {:?}",
            iter,
            single_res
        );
        assert!(
            single_res["execAfterDisposeVal"].is_null(),
            "iter {}: execAfterDisposeVal must be null: {:?}",
            iter,
            single_res
        );
        assert_eq!(
            single_res["inGetAfterDispose"],
            json!(false),
            "iter {}: 0ms-immediate getCommands after dispose must be false: {:?}",
            iter,
            single_res
        );
        assert!(!bridge.is_js_command(&single_cmd));
        assert!(!bridge.command_registry().has_command(&single_cmd));
    }

    // Verify stale d1.dispose() preserves active d2 registration and d2.dispose() cleans up.
    let stale_cmd = "stress.staleTokenCmd";
    let stale_res = bridge
        .request_execute_command("stress.staleTokenStep", vec![json!(stale_cmd)])
        .await
        .expect("stress.staleTokenStep failed");
    assert_eq!(stale_res["sameModule"], json!(false));
    assert_eq!(stale_res["lowerActiveVal"], json!("active_v2"));
    assert_eq!(stale_res["upperActiveVal"], json!("active_v2"));
    assert_eq!(stale_res["activeInGet"], json!(true));
    assert_eq!(
        stale_res["lowerAfterDisposeCode"],
        json!("COMMAND_NOT_FOUND")
    );
    assert_eq!(
        stale_res["upperAfterDisposeCode"],
        json!("COMMAND_NOT_FOUND")
    );
    assert_eq!(stale_res["afterDisposeInGet"], json!(false));
    assert!(!bridge.is_js_command(stale_cmd));
    assert!(!bridge.command_registry().has_command(stale_cmd));

    let status = proc.shutdown().await.expect("shutdown failed");
    assert!(!proc.is_running());
    assert!(
        status.is_some_and(|s| s.success()),
        "Node exited non-zero: {:?}",
        status
    );
    assert!(
        proc.stderr_tail().is_empty(),
        "Unexpected stderr during clean shutdown: {:?}",
        proc.stderr_tail()
    );
    drop(proc);
}

#[tokio::test]
async fn test_compat_phase10_vfs_and_text_document_content_provider() {
    use rustcode_ext_host::VfsEvent;

    let bridge = LanguageFeatureBridge::with_defaults();
    let rpc = Arc::new(RpcBridge::new());
    let bridge = LanguageFeatureBridge::new(
        bridge.provider_registry().clone(),
        rpc.clone(),
        bridge.lsp_manager().clone(),
    );

    // Register custom FS scheme & TextDocumentContentProvider scheme via RPC messages
    let _ = bridge
        .handle_rpc_message_result(
            "workspace.registerFileSystemProvider",
            json!({
                "scheme": "memfs",
                "options": { "isCaseSensitive": true, "isReadonly": false }
            }),
        )
        .await
        .unwrap();
    assert!(bridge.vfs_manager().has_file_system_scheme("memfs:///a.txt"));

    let _ = bridge
        .handle_rpc_message_result(
            "workspace.registerTextDocumentContentProvider",
            json!({ "scheme": "virtualdoc" }),
        )
        .await
        .unwrap();
    assert!(bridge
        .vfs_manager()
        .has_text_content_scheme("virtualdoc:///diff.rs"));

    // Resolve virtualdoc via workspace.openTextDocument RPC backed by vfs.provideTextDocumentContent
    let rpc_clone = rpc.clone();
    let vfs = bridge.vfs_manager().clone();
    let content_task = tokio::spawn(async move {
        vfs.request_provide_text_document_content(&rpc_clone, "virtualdoc:///diff.rs")
            .await
    });
    tokio::task::yield_now().await;
    let pending = rpc.take_outbound_requests();
    assert_eq!(pending.len(), 1);
    if let RpcMessage::Request { id, method, params } = &pending[0] {
        assert_eq!(method, "vfs.provideTextDocumentContent");
        assert_eq!(params["uri"], json!("virtualdoc:///diff.rs"));
        rpc.handle_incoming_response(*id, Some(json!("fn virtual_ok() {}")), None);
    } else {
        panic!("expected RpcMessage::Request");
    }
    let resolved = content_task.await.unwrap().unwrap();
    assert_eq!(resolved, "fn virtual_ok() {}");

    let events = bridge.vfs_manager().take_pending_events();
    assert!(events.iter().any(|e| matches!(
        e,
        VfsEvent::FileSystemRegistered { scheme, .. } if scheme == "memfs"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        VfsEvent::TextContentRegistered { scheme } if scheme == "virtualdoc"
    )));
}

#[tokio::test]
async fn test_compat_phase10_webview_view_and_log_output_channel() {
    use rustcode_ext_host::output::ExtLogLevel;

    let bridge = LanguageFeatureBridge::with_defaults();

    // 1. WebviewView registration, HTML update, bidirectional message queues
    bridge
        .handle_rpc_message_result(
            "window.registerWebviewViewProvider",
            json!({
                "viewId": "compat.sidebarView",
                "options": { "webviewOptions": { "retainContextWhenHidden": true } }
            }),
        )
        .await
        .unwrap();
    assert!(bridge
        .webview_view_manager()
        .has_provider("compat.sidebarView"));

    bridge
        .handle_rpc_message_result(
            "window.setWebviewViewHtml",
            json!({ "viewId": "compat.sidebarView", "html": "<h1>Sidebar</h1>" }),
        )
        .await
        .unwrap();
    let view = bridge
        .webview_view_manager()
        .get_view("compat.sidebarView")
        .unwrap();
    assert_eq!(view.html, "<h1>Sidebar</h1>");

    bridge
        .handle_rpc_message_result(
            "window.postMessageToWebviewView",
            json!({ "viewId": "compat.sidebarView", "message": { "ready": true } }),
        )
        .await
        .unwrap();
    let outbound = bridge
        .webview_view_manager()
        .drain_outbound_messages("compat.sidebarView");
    assert_eq!(outbound, vec![json!({ "ready": true })]);

    // 2. LogOutputChannel filtering
    bridge
        .handle_rpc_message_result(
            "window.createOutputChannel",
            json!({ "id": "log_1", "name": "CompatLog", "log": true }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message_result(
            "window.setOutputChannelLogLevel",
            json!({ "id": "log_1", "logLevel": 4 }), // Warning
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message_result(
            "window.logOutputChannelMessage",
            json!({ "id": "log_1", "level": 2, "message": "suppressed debug" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message_result(
            "window.logOutputChannelMessage",
            json!({ "id": "log_1", "level": 5, "message": "visible error" }),
        )
        .await
        .unwrap();

    let ch = bridge.output_manager().get_channel("log_1").unwrap();
    assert_eq!(ch.log_level, ExtLogLevel::Warning);
    assert!(!ch.content.contains("suppressed debug"));
    assert!(ch.content.contains("[ERROR] visible error"));
}

#[tokio::test]
async fn test_compat_phase10_secrets_isolation_and_tree_checkbox_dnd() {
    use rustcode_ext_host::provider::TreeItemCheckbox;

    let bridge = LanguageFeatureBridge::with_defaults();

    // 1. SecretStorage isolation across extensions
    bridge
        .secret_manager()
        .store("pub.extA", "token", "secret_a")
        .unwrap();
    bridge
        .secret_manager()
        .store("pub.extB", "token", "secret_b")
        .unwrap();
    assert_eq!(
        bridge.secret_manager().get("pub.extA", "token").unwrap().as_deref(),
        Some("secret_a")
    );
    assert_eq!(
        bridge.secret_manager().get("pub.extB", "token").unwrap().as_deref(),
        Some("secret_b")
    );
    bridge.secret_manager().delete("pub.extA", "token").unwrap();
    assert!(bridge.secret_manager().get("pub.extA", "token").unwrap().is_none());
    assert_eq!(
        bridge.secret_manager().get("pub.extB", "token").unwrap().as_deref(),
        Some("secret_b")
    );

    // 2. TreeItemCheckbox deserialization (numeric & object forms) + TreeViewOptionsMeta
    let cb_num: TreeItemCheckbox = serde_json::from_value(json!(1)).unwrap();
    assert_eq!(cb_num.state, 1);
    assert!(cb_num.tooltip.is_none());

    let cb_obj: TreeItemCheckbox =
        serde_json::from_value(json!({ "state": 0, "tooltip": "Toggle check" })).unwrap();
    assert_eq!(cb_obj.state, 0);
    assert_eq!(cb_obj.tooltip.as_deref(), Some("Toggle check"));

    bridge
        .handle_rpc_message_result(
            "treeView.setOptions",
            json!({
                "viewId": "compat.dndView",
                "showCollapseAll": true,
                "canSelectMany": true,
                "dragMimeTypes": ["text/plain"],
                "dropMimeTypes": ["application/vnd.code.tree.compat"],
                "manageCheckboxStateManually": false
            }),
        )
        .await
        .unwrap();
    let opts = bridge.tree_view_options("compat.dndView").unwrap();
    assert!(opts.show_collapse_all);
    assert!(opts.can_select_many);
    assert_eq!(opts.drag_mime_types, vec!["text/plain".to_string()]);
}

#[tokio::test]
async fn test_compat_phase10_problem_matchers_and_custom_execution_tasks() {
    use rustcode_ext_host::tasks::ExtTaskEvent;

    let bridge = LanguageFeatureBridge::with_defaults();
    let diag_mgr = bridge.diagnostic_manager();
    let matchers = bridge.task_manager().problem_matchers();

    let count = matchers
        .apply_task_output_to_diagnostics(
            "$tsc",
            None,
            "src/app.ts(14,5): error TS2322: Type 'string' is not assignable to type 'number'.",
            diag_mgr,
        )
        .unwrap();
    assert_eq!(count, 1);

    let diags = diag_mgr.get_diagnostics_for_uri("file://src/app.ts");
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].severity, Some(DiagnosticSeverity::Error));
    assert!(diags[0].message.contains("not assignable"));

    // CustomExecution write & close RPCs
    bridge
        .handle_rpc_message_result(
            "tasks.executeTask",
            json!({
                "id": "custom_task_1",
                "task": { "name": "CustomBuild", "source": "ext", "definition": { "type": "custom" } }
            }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message_result(
            "tasks.writeCustomExecution",
            json!({ "id": "custom_task_1", "data": "Building...\r\n" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message_result(
            "tasks.closeCustomExecution",
            json!({ "id": "custom_task_1", "exitCode": 0 }),
        )
        .await
        .unwrap();

    assert_eq!(
        bridge.task_manager().execution_output("custom_task_1").as_deref(),
        Some("Building...\r\n")
    );
    let events = bridge.task_manager().take_pending_events();
    assert!(events.iter().any(|e| matches!(
        e,
        ExtTaskEvent::CustomExecutionClose { id, exit_code: Some(0) } if id == "custom_task_1"
    )));
}

#[test]
fn test_compat_phase10_profiler_watchdog_and_node_runtime_check() {
    use rustcode_ext_host::profiler::ExtHostProfiler;
    use rustcode_ext_host::runtime_health::{inspect_node_runtime, ExtHostWatchdog, MINIMUM_NODE_MAJOR};
    use std::time::Duration;

    assert_eq!(MINIMUM_NODE_MAJOR, 18);
    let status = inspect_node_runtime(None, None);
    if status.binary_path.is_some() {
        assert!(status.meets_minimum);
    }

    let profiler = ExtHostProfiler::new();
    profiler.begin_activation("test.ext", "onStartupFinished");
    profiler.finish_activation("test.ext", true, None);
    profiler.record_rpc_call("workspace.openTextDocument", Duration::from_millis(2), true);
    let report = profiler.format_running_extensions_report();
    assert!(report.contains("test.ext"));

    let mut wd = ExtHostWatchdog::new(Duration::from_millis(20), Duration::from_millis(60), 2);
    let t0 = std::time::Instant::now();
    wd.mark_ping_sent(t0);
    wd.record_ack(t0 + Duration::from_millis(5), 5);
    assert!(matches!(
        wd.check_health(t0 + Duration::from_millis(10)),
        rustcode_ext_host::runtime_health::WatchdogHealth::Healthy { .. }
    ));
}

#[tokio::test]
async fn test_compat_phase10_live_node_vfs_webview_log_and_secrets_roundtrip() {
    use parking_lot::RwLock;
    use rustcode_ext_host::output::ExtLogLevel;
    use rustcode_ext_host::{ExtensionLoader, NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat};
    use std::time::Duration;

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let guard = TempDirGuard::new("rustcode_phase10_live");
    let ext_dir = guard.path().join("phase10_probe");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("package.json"),
        json!({
            "name": "phase10-probe",
            "publisher": "rustcode",
            "version": "1.0.0",
            "main": "./extension.js",
            "activationEvents": ["*"]
        })
        .to_string(),
    )
    .unwrap();

    let probe_js = r#"const vscode = require('vscode');

exports.activate = async function(context) {
  const files = new Map([['/hello.txt', Buffer.from('from-live-memfs', 'utf8')]]);
  const vfsDisp = vscode.workspace.registerFileSystemProvider('memfs', {
    onDidChangeFile: new vscode.EventEmitter().event,
    stat: (u) => ({ type: vscode.FileType.File, ctime: 1, mtime: 1, size: (files.get(u.path) || Buffer.alloc(0)).length }),
    readDirectory: () => [['hello.txt', vscode.FileType.File]],
    createDirectory: () => {},
    readFile: (u) => files.get(u.path) || Buffer.from(''),
    writeFile: (u, b) => { files.set(u.path, Buffer.from(b)); },
    delete: (u) => { files.delete(u.path); },
    rename: () => {}
  });

  const docDisp = vscode.workspace.registerTextDocumentContentProvider('vdoc', {
    provideTextDocumentContent: (u) => 'virtual:' + u.path
  });

  const received = [];
  const wvDisp = vscode.window.registerWebviewViewProvider('phase10.liveView', {
    resolveWebviewView(wv) {
      wv.title = 'Live Sidebar';
      wv.webview.html = '<section>Loaded</section>';
      wv.webview.onDidReceiveMessage((m) => received.push(m));
    }
  });

  const log = vscode.window.createOutputChannel('Phase10Live', { log: true });
  log.setLogLevel(vscode.LogLevel.Warning);
  log.debug('dropped-debug');
  log.error('live-error-entry');

  const cmdDisp = vscode.commands.registerCommand('phase10.checkSecretsAndView', async () => {
    await context.secrets.store('apiKey', 'secret-xyz');
    const fetched = await context.secrets.get('apiKey');
    await context.secrets.delete('apiKey');
    const afterDelete = await context.secrets.get('apiKey');
    return {
      fetched,
      afterDelete: afterDelete === undefined ? null : afterDelete,
      receivedCount: received.length
    };
  });

  context.subscriptions.push(vfsDisp, docDisp, wvDisp, log, cmdDisp);
  return { ok: true };
};
"#;
    std::fs::write(ext_dir.join("extension.js"), probe_js).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));

    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(shared_loader),
    );
    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![],
            cwd: Some(repo_root),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("Failed to spawn Node extension host");

    let ping_ms = bridge.ping_ext_host().await.expect("ping_ext_host failed");
    assert!(ping_ms < 5_000);
    assert!(bridge.profiler().snapshot().memory.is_some());

    bridge
        .activate_extension("rustcode.phase10-probe")
        .await
        .expect("activate_extension failed");

    for _ in 0..50 {
        if bridge.vfs_manager().has_file_system_scheme("memfs")
            && bridge.vfs_manager().has_text_content_scheme("vdoc")
            && bridge.webview_view_manager().has_provider("phase10.liveView")
            && bridge.command_registry().has_command("phase10.checkSecretsAndView")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let read_bytes = bridge
        .vfs_manager()
        .request_read_file(bridge.rpc_bridge(), "memfs:///hello.txt")
        .await
        .expect("vfs readFile failed");
    assert_eq!(String::from_utf8(read_bytes).unwrap(), "from-live-memfs");

    let resolved_vdoc = bridge
        .vfs_manager()
        .request_provide_text_document_content(bridge.rpc_bridge(), "vdoc:///readme.md")
        .await
        .expect("provideTextDocumentContent failed");
    assert_eq!(resolved_vdoc, "virtual:/readme.md");

    let resolved_wv = bridge
        .webview_view_manager()
        .request_resolve_webview_view(bridge.rpc_bridge(), "phase10.liveView", Some("Live Sidebar"))
        .await
        .expect("resolveWebviewView failed");
    assert_eq!(resolved_wv["resolved"], json!(true));

    bridge
        .webview_view_manager()
        .dispatch_message_to_js(bridge.rpc_bridge(), "phase10.liveView", json!({ "ping": 9 }))
        .await
        .expect("dispatch_message_to_js failed");

    let cmd_res = bridge
        .request_execute_command("phase10.checkSecretsAndView", vec![])
        .await
        .expect("command execution failed");
    assert_eq!(cmd_res["fetched"], json!("secret-xyz"));
    assert_eq!(cmd_res["afterDelete"], json!(null));
    assert!(cmd_res["receivedCount"].as_u64().unwrap_or(0) >= 1);

    let log_ch = bridge
        .output_manager()
        .get_channel_by_name("Phase10Live")
        .expect("Phase10Live output channel missing");
    assert_eq!(log_ch.log_level, ExtLogLevel::Warning);
    assert!(!log_ch.content.contains("dropped-debug"));
    assert!(log_ch.content.contains("[ERROR] live-error-entry"));

    let status = proc.shutdown().await.expect("shutdown failed");
    assert!(status.is_some_and(|s| s.success()));
    assert!(
        proc.stderr_tail().is_empty(),
        "Unexpected stderr during clean shutdown: {:?}",
        proc.stderr_tail()
    );
    drop(proc);
}
