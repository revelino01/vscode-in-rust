'use strict';

const { describe, test, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');

const {
  EXT_HOST_JS_DIR,
  freshVscode,
  loadExtHost,
  restoreRequireHook,
} = require('./helpers');

afterEach(() => {
  restoreRequireHook();
});

describe('vscode languages, LSP types, and provider registrations', () => {
  test('SignatureHelp, MarkdownString, SemanticTokensBuilder, InlayHint, CodeLens, DocumentLink, Hierarchy, SnippetString, WorkspaceEdit, and register*Provider', () => {
    const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));

    const md = new vscode.MarkdownString('**Sum** values');
    md.appendCodeblock('fn sum(a: i32, b: i32) -> i32', 'rust');
    assert.ok(md.value.includes('```rust'));

    const pA = new vscode.ParameterInformation('a: i32', 'First operand');
    const pB = new vscode.ParameterInformation('b: i32', 'Second operand');
    const sigInfo = new vscode.SignatureInformation('sum(a: i32, b: i32) -> i32', md);
    sigInfo.parameters = [pA, pB];
    sigInfo.activeParameter = 1;
    const sigHelp = new vscode.SignatureHelp();
    sigHelp.signatures = [sigInfo];
    sigHelp.activeSignature = 0;
    sigHelp.activeParameter = 1;
    assert.strictEqual(sigHelp.signatures[0].parameters.length, 2);

    const legend = new vscode.SemanticTokensLegend(['function', 'variable'], ['declaration', 'readonly']);
    const builder = new vscode.SemanticTokensBuilder(legend);
    builder.push(0, 3, 4, 0, 1); // line 0, col 3, len 4, function, declaration
    builder.push(0, 10, 1, 1, 2); // same line deltaChar = 7
    builder.push(2, 4, 5, 1, 0); // deltaLine = 2, col 4
    const tokens = builder.build('v1');
    assert.strictEqual(tokens.resultId, 'v1');
    assert.deepStrictEqual(Array.from(tokens.data), [0, 3, 4, 0, 1, 0, 7, 1, 1, 2, 2, 4, 5, 1, 0]);

    const hint = new vscode.InlayHint(
      new vscode.Position(0, 12),
      [new vscode.InlayHintLabelPart(': i32')],
      vscode.InlayHintKind.Type
    );
    assert.strictEqual(hint.kind, vscode.InlayHintKind.Type);

    const lens = new vscode.CodeLens(new vscode.Range(0, 0, 0, 10), {
      title: 'Run Test',
      command: 'test.run',
    });
    assert.strictEqual(lens.command.command, 'test.run');

    const linkUri = vscode.Uri.file('/workspace/README.md');
    const docLink = new vscode.DocumentLink(new vscode.Range(1, 0, 1, 10), linkUri);
    assert.ok(String(docLink.target).includes('README.md'));

    const itemUri = vscode.Uri.file('/workspace/src/main.rs');
    const r = new vscode.Range(0, 0, 0, 8);
    const callItem = new vscode.CallHierarchyItem(vscode.SymbolKind.Function, 'main', 'crate::main', itemUri, r, r);
    const incoming = new vscode.CallHierarchyIncomingCall(callItem, [r]);
    const outgoing = new vscode.CallHierarchyOutgoingCall(callItem, [r]);
    const typeItem = new vscode.TypeHierarchyItem(vscode.SymbolKind.Struct, 'Engine', 'crate::Engine', itemUri, r, r);
    assert.strictEqual(incoming.from.name, 'main');
    assert.strictEqual(outgoing.to.name, 'main');
    assert.strictEqual(typeItem.name, 'Engine');

    const snip = new vscode.SnippetString().appendText('fn ').appendTabstop(1).appendText('() {}');
    assert.strictEqual(snip.value, 'fn $1() {\\}');

    const wsEdit = new vscode.WorkspaceEdit();
    wsEdit.replace(itemUri, new vscode.Range(0, 0, 0, 2), 'pub fn');
    assert.strictEqual(wsEdit.size, 1);

    const disposables = [
      vscode.languages.registerSignatureHelpProvider({ language: 'rust' }, { provideSignatureHelp: () => sigHelp }, '(', ','),
      vscode.languages.registerImplementationProvider('rust', { provideImplementation: () => [new vscode.Location(itemUri, r)] }),
      vscode.languages.registerTypeDefinitionProvider('rust', { provideTypeDefinition: () => [new vscode.Location(itemUri, r)] }),
      vscode.languages.registerRenameProvider('rust', { provideRenameEdits: () => wsEdit }),
      vscode.languages.registerDocumentSemanticTokensProvider('rust', { provideDocumentSemanticTokens: () => tokens }, legend),
      vscode.languages.registerInlayHintsProvider('rust', { provideInlayHints: () => [hint] }),
      vscode.languages.registerCodeLensProvider('rust', { provideCodeLenses: () => [lens] }),
      vscode.languages.registerDocumentLinkProvider('rust', { provideDocumentLinks: () => [docLink] }),
      vscode.languages.registerCallHierarchyProvider('rust', {
        prepareCallHierarchy: () => [callItem],
        provideCallHierarchyIncomingCalls: () => [incoming],
        provideCallHierarchyOutgoingCalls: () => [outgoing],
      }),
      vscode.languages.registerTypeHierarchyProvider('rust', {
        prepareTypeHierarchy: () => [typeItem],
        provideTypeHierarchySupertypes: () => [typeItem],
        provideTypeHierarchySubtypes: () => [],
      }),
    ];
    assert.strictEqual(disposables.length, 10);
    for (const d of disposables) {
      assert.strictEqual(typeof d.dispose, 'function');
      d.dispose();
    }
  });
});

describe('vscode VFS, WebviewView, LogOutput, TreeView DnD, ShellIntegration, and CustomExecution', () => {
  test('enums and DataTransfer serialization', async () => {
    const { vscode } = loadExtHost({ mockRpc: () => null });

    assert.strictEqual(vscode.LogLevel.Off, 0);
    assert.strictEqual(vscode.LogLevel.Trace, 1);
    assert.strictEqual(vscode.LogLevel.Debug, 2);
    assert.strictEqual(vscode.LogLevel.Info, 3);
    assert.strictEqual(vscode.LogLevel.Warning, 4);
    assert.strictEqual(vscode.LogLevel.Error, 5);

    assert.strictEqual(vscode.FileChangeType.Changed, 1);
    assert.strictEqual(vscode.FileChangeType.Created, 2);
    assert.strictEqual(vscode.FileChangeType.Deleted, 3);

    assert.strictEqual(vscode.TreeItemCheckboxState.Unchecked, 0);
    assert.strictEqual(vscode.TreeItemCheckboxState.Checked, 1);

    const dt = new vscode.DataTransfer([
      ['text/plain', new vscode.DataTransferItem('hello')],
    ]);
    assert.strictEqual(await dt.get('text/plain').asString(), 'hello');
    dt.set('application/custom', { id: 7 });
    assert.deepStrictEqual(dt.toJSON(), {
      'text/plain': 'hello',
      'application/custom': { id: 7 },
    });
  });

  test('FileSystemProvider VFS and TextDocumentContentProvider roundtrip', async () => {
    const { vscode, rpc } = loadExtHost({ mockRpc: () => null });

    const files = new Map([['/init.txt', Buffer.from('initial-data', 'utf8')]]);
    const changeEmitter = new vscode.EventEmitter();
    const disp = vscode.workspace.registerFileSystemProvider('vfs-compat', {
      onDidChangeFile: changeEmitter.event,
      stat: (u) => ({
        type: vscode.FileType.File,
        ctime: 1,
        mtime: 2,
        size: (files.get(u.path) || Buffer.alloc(0)).length,
      }),
      readDirectory: () => [['init.txt', vscode.FileType.File]],
      createDirectory: () => {},
      readFile: (u) => files.get(u.path) || Buffer.alloc(0),
      writeFile: (u, b) => {
        files.set(u.path, Buffer.from(b));
      },
      delete: (u) => {
        files.delete(u.path);
      },
      rename: () => {},
    });

    const readRpc = await rpc.handleIncomingRequest('vfs.readFile', {
      uri: 'vfs-compat:///init.txt',
    });
    assert.strictEqual(Buffer.from(readRpc).toString('utf8'), 'initial-data');

    const wsTarget = vscode.Uri.parse('vfs-compat:///written.txt');
    await vscode.workspace.fs.writeFile(wsTarget, Buffer.from('written-by-api', 'utf8'));
    const roundtrip = await vscode.workspace.fs.readFile(wsTarget);
    assert.strictEqual(Buffer.from(roundtrip).toString('utf8'), 'written-by-api');
    await vscode.workspace.fs.delete(wsTarget);
    assert.strictEqual(files.has('/written.txt'), false);
    disp.dispose();

    const contentDisp = vscode.workspace.registerTextDocumentContentProvider('doc-compat', {
      provideTextDocumentContent: (u) => `rendered:${u.path}`,
    });
    const resolved = await rpc.handleIncomingRequest('vfs.provideTextDocumentContent', {
      uri: 'doc-compat:///notes.md',
    });
    assert.strictEqual(resolved, 'rendered:/notes.md');
    contentDisp.dispose();
  });

  test('WebviewViewProvider, LogOutputChannel, and TreeView drag-and-drop', async () => {
    const { vscode, rpc } = loadExtHost({ mockRpc: () => null });

    const inbound = [];
    const wvDisp = vscode.window.registerWebviewViewProvider('compat.panel', {
      resolveWebviewView(wvView) {
        wvView.title = 'Compat Sidebar';
        wvView.description = 'Compat View';
        wvView.webview.html = '<p>Active</p>';
        wvView.webview.onDidReceiveMessage((m) => inbound.push(m));
      },
    });
    const resolved = await rpc.handleIncomingRequest('window.resolveWebviewView', {
      viewId: 'compat.panel',
    });
    assert.strictEqual(resolved.resolved, true);
    assert.strictEqual(resolved.html, '<p>Active</p>');

    vscode.window._dispatchWebviewViewMessage({
      viewId: 'compat.panel',
      message: { action: 'ping', count: 1 },
    });
    assert.strictEqual(inbound.length, 1);
    assert.strictEqual(inbound[0].action, 'ping');
    wvDisp.dispose();

    const log = vscode.window.createOutputChannel('CompatLog', { log: true });
    log.setLogLevel(vscode.LogLevel.Warning);
    assert.strictEqual(log.logLevel, vscode.LogLevel.Warning);
    log.warn('warn sample');
    log.error('error sample');
    log.dispose();

    let dropSummary = '';
    const tv = vscode.window.createTreeView('compat.treeDnd', {
      showCollapseAll: true,
      canSelectMany: true,
      manageCheckboxStateManually: false,
      dragAndDropController: {
        dragMimeTypes: ['text/uri-list'],
        dropMimeTypes: ['text/uri-list'],
        handleDrag(sources, dt) {
          dt.set('text/uri-list', sources.join('|'));
        },
        handleDrop(target, dt) {
          dropSummary = `${target}:${dt.get('text/uri-list').value}`;
        },
      },
    });
    const dragRes = await rpc.handleIncomingRequest('treeView.handleDrag', {
      viewId: 'compat.treeDnd',
      sourceElementIds: ['item1', 'item2'],
    });
    assert.strictEqual(dragRes['text/uri-list'], 'item1|item2');
    await rpc.handleIncomingRequest('treeView.handleDrop', {
      viewId: 'compat.treeDnd',
      targetElementId: 'dirA',
      dataTransfer: dragRes,
    });
    assert.strictEqual(dropSummary, 'dirA:item1|item2');
    tv.dispose();
  });

  test('Terminal shellIntegration, CustomExecution task, extHost.ping, and module hook diagnostics', async () => {
    const { vscode, rpc } = loadExtHost({ mockRpc: () => null });

    const term = vscode.window.createTerminal({ name: 'compat-sh', cwd: '/workspace' });
    assert.ok(term.shellIntegration && typeof term.shellIntegration.executeCommand === 'function');
    let started = false;
    let ended = false;
    const sSub = vscode.window.onDidStartTerminalShellExecution(() => { started = true; });
    const eSub = vscode.window.onDidEndTerminalShellExecution(() => { ended = true; });
    const shellExec = await term.shellIntegration.executeCommand('cargo', ['--version']);
    assert.strictEqual(shellExec.commandLine.value, 'cargo --version');
    assert.ok(started && ended, 'Terminal shell execution events must fire');
    sSub.dispose();
    eSub.dispose();
    term.dispose();

    let opened = false;
    const task = new vscode.Task(
      { type: 'custom-compat' },
      vscode.TaskScope.Workspace,
      'CustomTask',
      'compat',
      new vscode.CustomExecution(async () => ({
        onDidWrite: new vscode.EventEmitter().event,
        onDidClose: new vscode.EventEmitter().event,
        open() {
          opened = true;
        },
        close() {},
      }))
    );
    const taskExec = await vscode.tasks.executeTask(task);
    await new Promise((r) => setTimeout(r, 20));
    assert.strictEqual(opened, true);
    taskExec.terminate();

    const ping = await rpc.handleIncomingRequest('extHost.ping', {});
    assert.strictEqual(ping.pong, true);
    assert.strictEqual(typeof ping.uptimeMs, 'number');
    assert.ok(ping.memory && typeof ping.memory.rssBytes === 'number');

    rpc.installVscodeModuleHook();
    const diag = rpc.getModuleResolutionDiagnostics();
    assert.strictEqual(diag.hookInstalled, true);
    assert.strictEqual(diag.mode, 'native-node');
    assert.strictEqual(diag.nativeBuiltinsAvailable, true);
  });
});

describe('vscode remote env, l10n bundles, tasks shapes, and workspace trust', () => {
  test('env.remoteName hydrates from environment and runtime updates', () => {
    const local = freshVscode({ RUSTCODE_REMOTE_NAME: undefined });
    assert.strictEqual(local.env.remoteName, undefined);
    const remote = freshVscode({ RUSTCODE_REMOTE_NAME: 'ssh-remote' });
    assert.strictEqual(remote.env.remoteName, 'ssh-remote');
    remote.env._hydrate({ remoteName: 'dev-container' });
    assert.strictEqual(remote.env.remoteName, 'dev-container');
    remote.env._hydrate({ remoteName: '' });
    assert.strictEqual(remote.env.remoteName, undefined);
  });

  test('l10n.t formats bundles with positional, named, and comment-scoped keys', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-l10n-'));
    try {
      const bundlePath = path.join(dir, 'bundle.l10n.de.json');
      fs.writeFileSync(
        bundlePath,
        JSON.stringify({
          'Hello {0}': 'Hallo {0}',
          'Open {file}': 'Öffne {file}',
          'Save/verb': { message: 'Speichern' },
        })
      );
      const vscode = freshVscode({ RUSTCODE_L10N_BUNDLE: bundlePath });
      assert.strictEqual(vscode.l10n.t('Hello {0}', 'Welt'), 'Hallo Welt');
      assert.strictEqual(vscode.l10n.t('Open {file}', { file: 'a.rs' }), 'Öffne a.rs');
      assert.strictEqual(vscode.l10n.t({ message: 'Save', comment: 'verb' }), 'Speichern');
      assert.strictEqual(vscode.l10n.t('Untranslated {0}', 1), 'Untranslated 1');
      assert.strictEqual(vscode.l10n.t('Keep {9}', 'x'), 'Keep {9}');
      assert.ok(vscode.l10n.bundle && vscode.l10n.uri.fsPath.endsWith('bundle.l10n.de.json'));
      vscode.l10n._setBundle(undefined);
      assert.strictEqual(vscode.l10n.t('Hello {0}', 'World'), 'Hello World');
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  test('Tasks API shapes used by tasks.json providers', () => {
    const vscode = freshVscode({});
    const exec = new vscode.ShellExecution('cargo build', { cwd: '/w' });
    assert.strictEqual(exec.commandLine, 'cargo build');
    const task = new vscode.Task(
      { type: 'shell', task: 'build' },
      vscode.TaskScope.Workspace,
      'build',
      'rustcode',
      exec,
      ['$rustc']
    );
    task.group = vscode.TaskGroup.Build;
    assert.strictEqual(task.name, 'build');
    assert.deepStrictEqual(task.problemMatchers, ['$rustc']);
    assert.strictEqual(task.group, vscode.TaskGroup.Build);
    const proc = new vscode.ProcessExecution('node', ['-v']);
    assert.deepStrictEqual(proc.args, ['-v']);
  });

  test('workspace trust Restricted Mode transitions and webview.asWebviewUri mapping', () => {
    const { vscode, rpc } = loadExtHost({ mockRpc: () => null });

    let grantCount = 0;
    const sub = vscode.workspace.onDidGrantWorkspaceTrust(() => {
      grantCount += 1;
    });

    rpc.dispatchNotification('workspace.onDidChangeTrust', { isTrusted: false });
    assert.strictEqual(vscode.workspace.isTrusted, false);

    rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
    assert.strictEqual(vscode.workspace.isTrusted, true);
    assert.strictEqual(grantCount, 1);

    // Repeat notifications in already-trusted state must not re-fire
    rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
    assert.strictEqual(grantCount, 1);
    sub.dispose();

    const panel = vscode.window.createWebviewPanel('trust.webview', 'TrustPanel', 1, {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.file('/workspace/media')],
    });
    const resourceUri = panel.webview.asWebviewUri(vscode.Uri.file('/workspace/media/index.js'));
    assert.strictEqual(resourceUri.scheme, 'rustcode-webview');
    assert.ok(resourceUri.path.endsWith('/media/index.js'));
    panel.dispose();
  });
});
