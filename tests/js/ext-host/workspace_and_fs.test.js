'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

describe('vscode.workspace folders, configuration, and trust', () => {
  test('workspaceFolders hydration, rootPath, getWorkspaceFolder, and asRelativePath', () => {
    const wsEvents = [];
    const wsSub = vscode.workspace.onDidChangeWorkspaceFolders((e) => wsEvents.push(e));
    rpc.dispatchNotification('workspace.onDidChangeWorkspaceFolders', {
      folders: [
        { uri: 'file:///C:/Work/App', name: 'App', path: 'C:\\Work\\App', index: 0 },
        { uri: 'file:///C:/Work/Lib', name: 'Lib', path: 'C:\\Work\\Lib', index: 1 },
      ],
    });
    assert.strictEqual(vscode.workspace.workspaceFolders.length, 2);
    assert.strictEqual(vscode.workspace.rootPath, 'C:\\Work\\App');
    const foundFolder = vscode.workspace.getWorkspaceFolder(vscode.Uri.parse('file:///c:/work/lib/src/index.ts'));
    assert.ok(foundFolder && foundFolder.name === 'Lib');
    assert.strictEqual(vscode.workspace.asRelativePath('C:\\Work\\Lib\\src\\index.ts'), 'Lib/src/index.ts');
    assert.strictEqual(vscode.workspace.asRelativePath('C:\\Work\\Lib\\src\\index.ts', false), 'src/index.ts');
    assert.strictEqual(wsEvents.length, 1);
    assert.strictEqual(wsEvents[0].added.length, 2);
    wsSub.dispose();
  });

  test('WorkspaceConfiguration nested keys, update refresh, async-safe inspect, direct proxy defaults, and prototype pollution guard', async () => {
    const wsCfg = vscode.workspace.getConfiguration('editor');
    wsCfg._data = { fontSize: 14, minimap: { enabled: true }, 'files.exclude': { '**/.git': true } };
    assert.strictEqual(wsCfg.get('minimap.enabled'), true);
    assert.strictEqual(wsCfg.has('minimap.enabled'), true);
    assert.strictEqual(wsCfg.get('missing.key', 42), 42);
    assert.strictEqual(wsCfg.inspect('fontSize').key, 'editor.fontSize');

    const cfgEvents = [];
    const cfgSub = vscode.workspace.onDidChangeConfiguration((e) => cfgEvents.push(e));
    rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
      affectedKeys: ['editor.tabSize'],
      config: { editor: { tabSize: 2, fontSize: 16 } },
    });
    assert.strictEqual(cfgEvents.length, 1);
    assert.strictEqual(cfgEvents[0].affectsConfiguration('editor.tabSize'), true);
    assert.strictEqual(cfgEvents[0].affectsConfiguration('editor'), true);
    assert.strictEqual(cfgEvents[0].affectsConfiguration('files.autoSave'), false);
    assert.strictEqual(vscode.workspace.getConfiguration('editor').get('tabSize'), 2);
    cfgSub.dispose();

    // Folder-scoped & non-file URI affectsConfiguration
    const scopedEvents = [];
    const sub = vscode.workspace.onDidChangeConfiguration((e) => scopedEvents.push(e));
    rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
      affectedKeys: ['editor.tabSize'],
      affectedFolderUris: ['file:///C:/Workspaces/RootA'],
    });
    rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
      affectedKeys: ['editor.tabSize'],
      affectedFolderUris: [],
    });
    assert.strictEqual(scopedEvents.length, 2);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.file('C:\\Workspaces\\RootA\\src\\a.rs')), true);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', { uri: vscode.Uri.file('C:\\Workspaces\\RootA') }), true);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.file('D:\\Projects\\App\\b.rs')), false);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.file('C:\\Workspaces\\RootA2\\x.rs')), false);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize'), true);
    assert.strictEqual(scopedEvents[1].affectsConfiguration('editor.tabSize', vscode.Uri.file('D:\\Projects\\App\\b.rs')), true);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.parse('untitled:Untitled-1')), false);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', 'untitled:Untitled-1'), false);
    assert.strictEqual(scopedEvents[0].affectsConfiguration('editor.tabSize', { uri: vscode.Uri.parse('https://example.com/doc') }), false);
    assert.strictEqual(scopedEvents[1].affectsConfiguration('editor.tabSize', vscode.Uri.parse('untitled:Untitled-1')), true);
    sub.dispose();

    const savedCall = rpc.call;
    const captured = [];
    rpc.call = async (method, params) => {
      captured.push({ method, params });
      if (method === 'workspace.updateConfiguration') return { updated: true, key: params.key };
      if (method === 'workspace.getConfiguration') return { tabSize: 8, fontSize: 16 };
      return null;
    };
    try {
      const edCfg = vscode.workspace.getConfiguration('editor');
      await edCfg.update('tabSize', 8, vscode.ConfigurationTarget.Workspace);
      assert.strictEqual(edCfg.get('tabSize'), 8);

      // Async-safe inspect + overrideInLanguage
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['*'],
        config: { editor: { tabSize: 2 }, '[rust]': { 'editor.tabSize': 4 } },
        defaults: { editor: { tabSize: 4 } },
        globalConfig: { editor: { tabSize: 2 }, '[rust]': { 'editor.tabSize': 4 } },
        workspaceConfig: { editor: { tabSize: 8 } },
      });
      const cfg = vscode.workspace.getConfiguration('editor', { languageId: 'rust' });
      const insp = cfg.inspect('tabSize');
      assert.strictEqual(insp.defaultValue, 4);
      assert.strictEqual(insp.globalValue, 2);
      assert.strictEqual(insp.workspaceValue, 8);
      assert.strictEqual(insp.globalLanguageValue, 4);
      await cfg.update('tabSize', 4, vscode.ConfigurationTarget.Global, true);
      assert.ok(captured.some((r) => r.method === 'workspace.updateConfiguration' && r.params.overrideInLanguage === true));
    } finally {
      rpc.call = savedCall;
    }

    // Direct property access + contributed dotted defaults
    vscode.workspace._registerExtensionConfigDefaults({
      contributes: {
        configuration: {
          properties: {
            'realVsixTest.enabled': { type: 'boolean', default: true },
            'realVsixTest.nested.tagGroups': { type: 'object', default: { fix: ['FIXME'] } },
            'realVsixTest.nested.maxCount': { type: 'number', default: 42 },
          },
        },
      },
    });
    const cfgRoot = vscode.workspace.getConfiguration('realVsixTest');
    assert.strictEqual(cfgRoot.enabled, true);
    assert.strictEqual(cfgRoot.get('enabled'), true);
    assert.ok('enabled' in cfgRoot);
    assert.ok(Object.keys(cfgRoot).includes('enabled'));
    const cfgNested = vscode.workspace.getConfiguration('realVsixTest.nested');
    assert.strictEqual(cfgNested.tagGroups.fix[0], 'FIXME');
    assert.strictEqual(cfgNested.maxCount, 42);
    assert.strictEqual(cfgRoot.inspect('enabled').defaultValue, true);

    // Security regression (CWE-1321): prototype pollution protection
    vscode.workspace._registerExtensionConfigDefaults({
      contributes: {
        configuration: {
          properties: {
            '__proto__.polluted': { type: 'boolean', default: true },
            'foo.__proto__.polluted': { type: 'boolean', default: true },
            'constructor.prototype.polluted': { type: 'boolean', default: true },
            'safeProtoTest.ok': { type: 'boolean', default: true },
          },
        },
        configurationDefaults: JSON.parse('{"__proto__":{"polluted":true},"nested":{"__proto__":{"polluted2":true}}}'),
      },
    });
    rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
      config: JSON.parse('{"__proto__":{"polluted":true},"constructor":{"prototype":{"polluted":true}},"__proto__.polluted":true,"safeProtoTest.fromHost":7}'),
      defaults: JSON.parse('{"__proto__":{"polluted":true},"constructor.prototype.polluted":true}'),
      affectedKeys: ['*'],
    });
    assert.strictEqual(({}).polluted, undefined);
    assert.strictEqual(Object.prototype.polluted, undefined);
    assert.strictEqual(({}).polluted2, undefined);
    assert.strictEqual(Object.prototype.polluted2, undefined);
    const safeCfg = vscode.workspace.getConfiguration('safeProtoTest');
    assert.strictEqual(safeCfg.ok, true);
    assert.strictEqual(safeCfg.fromHost, 7);
  });

  test('Workspace Trust Restricted Mode and onDidGrantWorkspaceTrust single-fire', () => {
    let grantEvents = 0;
    const trustDisp = vscode.workspace.onDidGrantWorkspaceTrust(() => {
      grantEvents += 1;
    });
    try {
      rpc.dispatchNotification('workspace.onDidChangeTrust', { isTrusted: false });
      assert.strictEqual(vscode.workspace.isTrusted, false);
      rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
      assert.strictEqual(vscode.workspace.isTrusted, true);
      assert.strictEqual(grantEvents, 1);
      rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
      assert.strictEqual(grantEvents, 1);
    } finally {
      trustDisp.dispose();
    }
  });
});

describe('vscode.workspace documents, file system, VFS, watchers, and file lifecycle', () => {
  test('openTextDocument Windows path, untitled, 0-arg, CRLF TextDocumentProxy, and incremental contentChanges', async () => {
    await vscode.workspace.openTextDocument('/workspace/main.rs');

    const savedCall = rpc.call;
    const openPayloads = [];
    rpc.call = async (method, params) => {
      if (method === 'workspace.openTextDocument') {
        openPayloads.push(params);
        if (!('uri' in params)) {
          return { uri: 'untitled:Untitled-1', fileName: 'Untitled-1', languageId: 'plaintext', text: '', isUntitled: true };
        }
        return null;
      }
      if (method === 'workspace.saveTextDocument') return true;
      return savedCall.call(rpc, method, params);
    };
    try {
      await vscode.workspace.openTextDocument('C:\\workspace\\src\\main.rs');
      assert.strictEqual(openPayloads[0].uri, 'file:///C:/workspace/src/main.rs');

      await vscode.workspace.openTextDocument('untitled:Untitled-1');
      assert.ok(openPayloads[1].uri === 'untitled://Untitled-1' || openPayloads[1].uri === 'untitled:Untitled-1');

      const untitled = await vscode.workspace.openTextDocument();
      assert.strictEqual('uri' in openPayloads[2], false);
      assert.strictEqual(untitled.isUntitled, true);

      // CRLF TextDocumentProxy
      const crlfDoc = new vscode.workspace._TextDocumentProxy({
        uri: 'file:///C:/Work/App/crlf.txt',
        text: 'alpha\r\nbeta\r\ngamma',
        eol: vscode.EndOfLine.CRLF,
        isDirty: true,
      });
      assert.strictEqual(crlfDoc.lineCount, 3);
      assert.strictEqual(crlfDoc.lineAt(0).text, 'alpha');
      assert.strictEqual(crlfDoc.getText(new vscode.Range(0, 0, 0, 99)), 'alpha');
      assert.strictEqual(crlfDoc.getText(new vscode.Range(0, 2, 1, 2)), 'pha\r\nbe');
      assert.strictEqual(crlfDoc.offsetAt(new vscode.Position(1, 0)), 7);
      assert.strictEqual(crlfDoc.positionAt(7).line, 1);
      assert.strictEqual(crlfDoc.positionAt(7).character, 0);
      assert.strictEqual(crlfDoc.positionAt(6).line, 0);
      assert.strictEqual(crlfDoc.positionAt(6).character, 5);
      assert.strictEqual(await crlfDoc.save(), true);
      assert.strictEqual(crlfDoc.isDirty, false);
    } finally {
      rpc.call = savedCall;
    }

    // Incremental onDidChangeTextDocument contentChanges
    let lastChangeEv = null;
    const chgDisp = vscode.workspace.onDidChangeTextDocument((ev) => { lastChangeEv = ev; });
    try {
      rpc.dispatchNotification('workspace.onDidOpenTextDocument', {
        uri: 'file:///proj/inc.txt',
        languageId: 'plaintext',
        version: 1,
        text: 'hello world',
      });
      rpc.dispatchNotification('workspace.onDidChangeTextDocument', {
        document: { uri: 'file:///proj/inc.txt', version: 2 },
        contentChanges: [{ range: { start: { line: 0, character: 6 }, end: { line: 0, character: 11 } }, text: 'rustcode' }],
      });
      assert.strictEqual(lastChangeEv.document.getText(), 'hello rustcode');
      assert.ok(lastChangeEv.contentChanges[0].range instanceof vscode.Range);
    } finally {
      chgDisp.dispose();
    }
  });

  test('findFiles, workspace.fs (local & custom-scheme RPC), VFS providers, FileSystemWatcher, and onWillSave/onWillCreate waitUntil', async () => {
    const savedCall = rpc.call;
    const captured = [];
    rpc.call = async (method, params) => {
      captured.push({ method, params });
      if (method === 'workspace.findFiles') return ['file:///C:/Work/App/src/main.rs'];
      if (method === 'fs.stat') return { size: 12, isFile: true, isDirectory: false, isSymbolicLink: false, mtimeMs: 100 };
      if (method === 'fs.readdir') return [{ name: 'a.rs', isFile: true, isDirectory: false, isSymbolicLink: false }];
      return null;
    };
    try {
      const foundUris = await vscode.workspace.findFiles('**/*.rs');
      assert.strictEqual(foundUris.length, 1);
      assert.ok(foundUris[0] instanceof vscode.Uri);

      const st = await vscode.workspace.fs.stat(vscode.Uri.file('/a.rs'));
      assert.ok((st.type & vscode.FileType.File) !== 0 && st.size === 12);
      const dirEntries = await vscode.workspace.fs.readDirectory(vscode.Uri.file('/'));
      assert.strictEqual(dirEntries[0][0], 'a.rs');
      assert.ok((dirEntries[0][1] & vscode.FileType.File) !== 0);

      // Custom-scheme RPC routing for remote scheme not registered locally
      await vscode.workspace.fs.createDirectory(vscode.Uri.parse('remote-vfs://srv/dir'));
      await vscode.workspace.fs.delete(vscode.Uri.parse('remote-vfs://srv/dir/a'), { recursive: true });
      await vscode.workspace.fs.rename(vscode.Uri.parse('remote-vfs://srv/a'), vscode.Uri.parse('remote-vfs://srv/b'), { overwrite: true });
      await vscode.workspace.fs.copy(vscode.Uri.parse('remote-vfs://srv/b'), vscode.Uri.parse('remote-vfs://srv/c'), { overwrite: true });
      assert.ok(captured.some((r) => r.method === 'workspace.fs.createDirectory' && r.params.uri === 'remote-vfs://srv/dir'));
      assert.ok(captured.some((r) => r.method === 'workspace.fs.delete' && r.params.uri === 'remote-vfs://srv/dir/a'));
      assert.ok(captured.some((r) => r.method === 'workspace.fs.rename' && r.params.source === 'remote-vfs://srv/a'));
      assert.ok(captured.some((r) => r.method === 'workspace.fs.copy' && r.params.source === 'remote-vfs://srv/b'));
    } finally {
      rpc.call = savedCall;
    }

    // VFS FileSystemProvider + TextDocumentContentProvider
    const memFiles = new Map([['/hello.txt', Buffer.from('hello vfs', 'utf8')]]);
    const vfsDisp = vscode.workspace.registerFileSystemProvider('memfs', {
      onDidChangeFile: new vscode.EventEmitter().event,
      stat: () => ({ type: vscode.FileType.File, ctime: 0, mtime: 1, size: 9 }),
      readDirectory: () => [['hello.txt', vscode.FileType.File]],
      createDirectory() {},
      readFile: (u) => memFiles.get(u.path) || Buffer.from(''),
      writeFile: (u, bytes) => { memFiles.set(u.path, Buffer.from(bytes)); },
      delete: (u) => { memFiles.delete(u.path); },
      rename() {},
    });
    try {
      const readBytes = await rpc.handleIncomingRequest('vfs.readFile', { uri: 'memfs:///hello.txt' });
      assert.strictEqual(Buffer.from(readBytes).toString('utf8'), 'hello vfs');
      await vscode.workspace.fs.writeFile(vscode.Uri.parse('memfs:///new.txt'), Buffer.from('abc'));
      const newRead = await vscode.workspace.fs.readFile(vscode.Uri.parse('memfs:///new.txt'));
      assert.strictEqual(Buffer.from(newRead).toString('utf8'), 'abc');
    } finally {
      vfsDisp.dispose();
    }

    const docDisp = vscode.workspace.registerTextDocumentContentProvider('git-show', {
      provideTextDocumentContent: (uri) => `content for ${uri.path}`,
    });
    try {
      const resolvedDoc = await rpc.handleIncomingRequest('vfs.provideTextDocumentContent', { uri: 'git-show:///lib.rs' });
      assert.strictEqual(resolvedDoc, 'content for /lib.rs');
    } finally {
      docDisp.dispose();
    }

    // FileSystemWatcher
    const watcher = vscode.workspace.createFileSystemWatcher('**/*.ts', false, false, true);
    const watchedEvents = [];
    watcher.onDidCreate((u) => watchedEvents.push(['create', u.toString()]));
    watcher.onDidChange((u) => watchedEvents.push(['change', u.toString()]));
    watcher.onDidDelete((u) => watchedEvents.push(['delete', u.toString()]));
    rpc.dispatchNotification('workspace.fileSystemWatcherEvent', { id: watcher._id, type: 'create', uri: 'file:///proj/a.ts' });
    rpc.dispatchNotification('workspace.fileSystemWatcherEvent', { id: watcher._id, type: 'delete', uri: 'file:///proj/a.ts' });
    assert.deepStrictEqual(watchedEvents, [['create', 'file:///proj/a.ts']]);
    watcher.dispose();

    // onWillSaveTextDocument & onWillCreateFiles waitUntil
    rpc.dispatchNotification('workspace.onDidOpenTextDocument', {
      uri: 'file:///proj/demo.ts',
      languageId: 'typescript',
      version: 1,
      text: 'const x = 1;',
    });
    const willSaveDisp = vscode.workspace.onWillSaveTextDocument((e) => {
      e.waitUntil(Promise.resolve([vscode.TextEdit.insert(new vscode.Position(0, 0), '// formatted\n')]));
    });
    try {
      const willSaveRes = await rpc.handleIncomingRequest('workspace.willSaveTextDocument', {
        uri: 'file:///proj/demo.ts',
        reason: vscode.TextDocumentSaveReason.Manual,
      });
      assert.strictEqual(willSaveRes.edits.length, 1);
      assert.strictEqual(willSaveRes.edits[0].newText, '// formatted\n');
    } finally {
      willSaveDisp.dispose();
    }

    const willCreateDisp = vscode.workspace.onWillCreateFiles((e) => {
      const we = new vscode.WorkspaceEdit();
      we.insert(e.files[0], new vscode.Position(0, 0), '// header');
      e.waitUntil(Promise.resolve(we));
    });
    try {
      const willCreateRes = await rpc.handleIncomingRequest('workspace.willCreateFiles', { files: ['file:///proj/created.ts'] });
      assert.strictEqual(willCreateRes.edits.length, 1);
    } finally {
      willCreateDisp.dispose();
    }
  });
});
