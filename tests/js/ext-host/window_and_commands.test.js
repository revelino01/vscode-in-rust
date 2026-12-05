'use strict';

const { describe, test, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');
const { PassThrough } = require('stream');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

afterEach(() => {
  rpc.setSyncHandler(null);
  rpc.stopStdioTransport();
});

describe('vscode.window output channels, terminals, status bar, and webviews', () => {
  test('OutputChannel, LogOutputChannel, and Terminal lifecycle and RPCs', () => {
    const savedCall = rpc.call;
    const calls = [];
    rpc.call = async (method, params) => {
      calls.push({ method, params });
      return null;
    };
    try {
      const outChannel = vscode.window.createOutputChannel('RustCode Build', 'log');
      assert.strictEqual(outChannel.name, 'RustCode Build');
      outChannel.append('compiling ');
      outChannel.appendLine('done');
      outChannel.replace('replaced line\n');
      outChannel.show(true);
      outChannel.show(1, false);
      outChannel.hide();
      outChannel.clear();
      outChannel.dispose();

      for (const expectedMethod of [
        'window.createOutputChannel',
        'window.appendOutputChannel',
        'window.replaceOutputChannel',
        'window.showOutputChannel',
        'window.hideOutputChannel',
        'window.clearOutputChannel',
        'window.disposeOutputChannel',
      ]) {
        assert.ok(calls.some((c) => c.method === expectedMethod), `Missing RPC ${expectedMethod}`);
      }

      const logCh = vscode.window.createOutputChannel('CompatLog', { log: true });
      logCh.setLogLevel(vscode.LogLevel.Warning);
      assert.strictEqual(logCh.logLevel, vscode.LogLevel.Warning);
      logCh.warn('disk almost full');
      logCh.dispose();

      const termHandle = vscode.window.createTerminal('Rust Shell');
      assert.strictEqual(termHandle.name, 'Rust Shell');
      termHandle.show(true);
      termHandle.sendText('echo ok');
      termHandle.dispose();

      for (const expectedMethod of [
        'window.createTerminal',
        'window.showTerminal',
        'window.sendTerminalText',
        'window.disposeTerminal',
      ]) {
        assert.ok(calls.some((c) => c.method === expectedMethod), `Missing RPC ${expectedMethod}`);
      }
    } finally {
      rpc.call = savedCall;
    }
  });

  test('WebviewPanel, CustomEditorProvider (text & binary), WebviewViewProvider, and asWebviewUri', async () => {
    assert.strictEqual(typeof vscode.window.createWebviewPanel, 'function');
    assert.strictEqual(typeof vscode.window.registerCustomEditorProvider, 'function');

    const wvPanel = vscode.window.createWebviewPanel('catCoding', 'Cat Coding', 1, { enableScripts: true });
    wvPanel.webview.html = '<h1>Meow</h1>';
    assert.strictEqual(wvPanel.webview.html, '<h1>Meow</h1>');
    wvPanel.webview.postMessage({ type: 'ping' });
    wvPanel.reveal(1);
    wvPanel.dispose();

    const textCustomDisp = vscode.window.registerCustomEditorProvider(
      'catEdit.catScratch',
      {
        resolveCustomTextEditor(doc, webviewPanel) {
          webviewPanel.webview.html = '<p>' + doc.getText() + '</p>';
        },
      },
      { webviewOptions: { enableScripts: true } }
    );
    try {
      const resolvedTextCustom = await rpc.handleIncomingRequest('window.resolveCustomEditor', {
        viewType: 'catEdit.catScratch',
        uri: 'file:///demo.cscratch',
        panelId: 'ce_1',
        text: 'hello scratch',
      });
      assert.strictEqual(resolvedTextCustom.resolved, true);
      assert.strictEqual(resolvedTextCustom.html, '<p>hello scratch</p>');

      const resolvedAlias = await rpc.handleIncomingRequest('CustomEditor.resolveCustomTextEditor', {
        viewType: 'catEdit.catScratch',
        uri: 'file:///demo.cscratch',
        panelId: 'ce_1b',
        text: 'alias scratch',
      });
      assert.strictEqual(resolvedAlias.resolved, true);
      assert.strictEqual(resolvedAlias.html, '<p>alias scratch</p>');
    } finally {
      textCustomDisp.dispose();
    }

    let customDocSaved = false;
    let customDocSavedAs = false;
    let customDocReverted = false;
    let customDocBackedUp = false;
    let customDocDisposed = false;
    const binCustomDisp = vscode.window.registerCustomEditorProvider(
      'catEdit.hexViewer',
      {
        openCustomDocument(docUri) {
          return { uri: docUri, dispose() { customDocDisposed = true; } };
        },
        resolveCustomEditor(doc, webviewPanel) {
          webviewPanel.webview.html = '<div>' + doc.uri.toString() + '</div>';
        },
        saveCustomDocument() {
          customDocSaved = true;
        },
        saveCustomDocumentAs() {
          customDocSavedAs = true;
        },
        revertCustomDocument() {
          customDocReverted = true;
        },
        backupCustomDocument() {
          customDocBackedUp = true;
          return { id: 'backup_1', delete() {} };
        },
      },
      { supportsMultipleEditorsPerDocument: true }
    );
    try {
      await rpc.handleIncomingRequest('window.openCustomDocument', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
      });
      const resolvedBinCustom = await rpc.handleIncomingRequest('CustomEditor.resolveCustomEditor', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
        panelId: 'ce_2',
      });
      assert.strictEqual(resolvedBinCustom.resolved, true);
      await rpc.handleIncomingRequest('window.saveCustomDocument', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
      });
      await rpc.handleIncomingRequest('window.saveCustomDocumentAs', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
        destination: 'file:///demo_copy.bin',
      });
      await rpc.handleIncomingRequest('window.revertCustomDocument', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
      });
      const backupRes = await rpc.handleIncomingRequest('window.backupCustomDocument', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
        context: { destination: 'file:///backup.bin' },
      });
      assert.ok(customDocSaved && customDocSavedAs && customDocReverted && customDocBackedUp);
      assert.strictEqual(backupRes.id, 'backup_1');

      await rpc.handleIncomingRequest('CustomEditor.closeCustomDocument', {
        viewType: 'catEdit.hexViewer',
        uri: 'file:///demo.bin',
      });
      assert.strictEqual(customDocDisposed, true);
    } finally {
      binCustomDisp.dispose();
    }

    // WebviewViewProvider
    const receivedWvMsgs = [];
    const wvDisp = vscode.window.registerWebviewViewProvider('rustcode.explorerAssistant', {
      resolveWebviewView(wv) {
        wv.title = 'Assistant';
        wv.webview.html = '<h1>Ready</h1>';
        wv.webview.onDidReceiveMessage((m) => receivedWvMsgs.push(m));
      },
    });
    try {
      const resWv = await rpc.handleIncomingRequest('window.resolveWebviewView', { viewId: 'rustcode.explorerAssistant' });
      assert.strictEqual(resWv.resolved, true);
      assert.strictEqual(resWv.html, '<h1>Ready</h1>');
      vscode.window._dispatchWebviewViewMessage({ viewId: 'rustcode.explorerAssistant', message: { ping: 42 } });
      assert.strictEqual(receivedWvMsgs.length, 1);
      assert.strictEqual(receivedWvMsgs[0].ping, 42);
    } finally {
      wvDisp.dispose();
    }

    // asWebviewUri mapping
    const samplePanel = vscode.window.createWebviewPanel('sec.wv', 'SecPanel', 1, {
      enableScripts: false,
      localResourceRoots: [vscode.Uri.file('/tmp/assets')],
    });
    const mappedUri = samplePanel.webview.asWebviewUri(vscode.Uri.file('/tmp/assets/app.js'));
    assert.strictEqual(mappedUri.scheme, 'rustcode-webview');
    assert.ok(mappedUri.path.endsWith('/assets/app.js'));
    samplePanel.dispose();
  });

  test('webview.postMessage resolves false on transport close without unhandledRejection and rejects on active transport error', async () => {
    const unhandled = [];
    const onUnhandled = (reason) => unhandled.push(reason);
    process.on('unhandledRejection', onUnhandled);
    const clientIn = new PassThrough();
    const clientOut = new PassThrough();
    try {
      let pauseCalled = false;
      const origPause = clientIn.pause.bind(clientIn);
      clientIn.pause = () => {
        pauseCalled = true;
        return origPause();
      };
      rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
      assert.strictEqual(clientIn.isPaused(), false);
      const panel = vscode.window.createWebviewPanel('iter3.wv', 'Iter3 Webview', vscode.ViewColumn.One);
      const postPromise = panel.webview.postMessage({ ping: 1 });
      rpc.stopStdioTransport();
      assert.strictEqual(pauseCalled, true);
      assert.strictEqual(clientIn.isPaused(), true);
      const postResult = await postPromise;
      await new Promise((r) => setTimeout(r, 20));
      assert.strictEqual(postResult, false);
      assert.strictEqual(unhandled.length, 0);
      panel.dispose();

      const savedCallWv = rpc.call;
      rpc.call = async () => {
        const err = new Error('active webview failure');
        err.code = 'INTERNAL_ERROR';
        throw err;
      };
      try {
        const panel2 = vscode.window.createWebviewPanel('iter3.wv2', 'Iter3 Webview 2', vscode.ViewColumn.One);
        await assert.rejects(() => panel2.webview.postMessage({ ping: 2 }), (e) => e.code === 'INTERNAL_ERROR');
        panel2.dispose();
      } finally {
        rpc.call = savedCallWv;
      }
    } finally {
      process.off('unhandledRejection', onUnhandled);
      rpc.stopStdioTransport();
    }
  });
});

describe('vscode.window TreeDataProvider and TreeView', () => {
  test('TreeItem, registerTreeDataProvider, createTreeView, getChildren/getTreeItem aliases, and Windows resourceUri normalization', async () => {
    const sampleTreeItem = new vscode.TreeItem('src', vscode.TreeItemCollapsibleState.Collapsed);
    sampleTreeItem.id = 'node_src';
    sampleTreeItem.contextValue = 'folder';
    assert.strictEqual(sampleTreeItem.label, 'src');
    assert.strictEqual(sampleTreeItem.collapsibleState, 1);

    const winUri = vscode.Uri.file('C:\\workspace\\src\\lib.rs');
    const winTreeItem = new vscode.TreeItem(winUri);
    assert.strictEqual(winTreeItem.label, 'lib.rs');

    const treeDisp = vscode.window.registerTreeDataProvider('m1.treeView', {
      getTreeItem(el) {
        return el;
      },
      getChildren(el) {
        if (!el) return [sampleTreeItem];
        const child = new vscode.TreeItem(vscode.Uri.file('/workspace/src/main.rs'));
        child.id = 'node_main';
        return [child];
      },
    });
    try {
      const rootTreeItems = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'm1.treeView' });
      assert.strictEqual(rootTreeItems.length, 1);
      assert.strictEqual(rootTreeItems[0].label, 'src');

      const childTreeItems = await rpc.handleIncomingRequest('TreeDataProvider.getChildren', {
        providerId: 'm1.treeView',
        element: 'node_src',
      });
      assert.strictEqual(childTreeItems.length, 1);
      assert.strictEqual(childTreeItems[0].label, 'main.rs');

      const treeItemViaAlias = await rpc.handleIncomingRequest('TreeData.getTreeItem', {
        providerId: 'm1.treeView',
        element: 'node_src',
      });
      assert.strictEqual(treeItemViaAlias.label, 'src');
    } finally {
      treeDisp.dispose();
    }

    const tvHandle = vscode.window.createTreeView('m1.treeViewHandle', {
      treeDataProvider: { getTreeItem: (e) => e, getChildren: () => [] },
    });
    assert.strictEqual(tvHandle.viewId, 'm1.treeViewHandle');
    tvHandle.dispose();

    const winTreeDisp = vscode.window.registerTreeDataProvider('m1.winTree', {
      getTreeItem: (el) => el,
      getChildren: () => [{ resourceUri: { fsPath: 'C:\\workspace\\src\\main.rs' } }],
    });
    try {
      const winItems = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'm1.winTree' });
      assert.strictEqual(winItems.length, 1);
      assert.strictEqual(winItems[0].label, 'main.rs');
    } finally {
      winTreeDisp.dispose();
    }
  });

  test('synthetic handles, explicit TreeItem.id, resourceUri fallback, resolveTreeItem, reveal, selection, DnD, and dispose', async () => {
    const savedCall = rpc.call;
    const treeCalls = [];
    rpc.call = async (method, params) => {
      treeCalls.push({ method, params });
      return { ok: true };
    };
    try {
      const emitter = new vscode.EventEmitter();
      const objA = { name: 'FolderA', children: [{ name: 'Child1' }] };
      const treeView = vscode.window.createTreeView('m12.tree', {
        treeDataProvider: {
          onDidChangeTreeData: emitter.event,
          getTreeItem(el) {
            const ti = new vscode.TreeItem(
              el.name,
              el.children ? vscode.TreeItemCollapsibleState.Collapsed : vscode.TreeItemCollapsibleState.None
            );
            ti.resourceUri = vscode.Uri.file('C:\\proj\\src\\file.rs');
            return ti;
          },
          getChildren(el) {
            return el ? (el.children || []) : [objA];
          },
          resolveTreeItem(item) {
            item.tooltip = 'Resolved Tooltip';
            return item;
          },
        },
      });
      const rootItems = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'm12.tree' });
      assert.strictEqual(rootItems.length, 1);
      assert.ok(rootItems[0].id.startsWith('__rustcode_tree_m12.tree_'));
      assert.ok(rootItems[0].resourceUri.includes('file.rs'));
      const childItems = await rpc.handleIncomingRequest('treeView.getChildren', {
        providerId: 'm12.tree',
        element: rootItems[0].id,
      });
      assert.strictEqual(childItems[0].label, 'Child1');
      const resolvedItem = await rpc.handleIncomingRequest('treeView.resolveTreeItem', {
        providerId: 'm12.tree',
        element: rootItems[0].id,
      });
      assert.strictEqual(resolvedItem.tooltip, 'Resolved Tooltip');

      emitter.fire(objA);
      const changeCall = treeCalls.find((c) => c.method === 'treeView.onDidChangeTreeData');
      assert.strictEqual(changeCall.params.elementIds[0], rootItems[0].id);
      treeView.dispose();
      const callsBefore = treeCalls.length;
      emitter.fire();
      assert.strictEqual(treeCalls.length, callsBefore, 'treeView.dispose() must unsubscribe onDidChangeTreeData');

      // Explicit TreeItem.id & TreeItem(undefined) + resourceUri fallback
      treeCalls.length = 0;
      const emitter2 = new vscode.EventEmitter();
      const hybridEl = { name: 'Hybrid' };
      const fallbackEl = { name: 'Fallback' };
      const disp = vscode.window.registerTreeDataProvider('iter2.tree', {
        onDidChangeTreeData: emitter2.event,
        getChildren(el) {
          return el ? [] : [hybridEl, fallbackEl];
        },
        getTreeItem(el) {
          if (el === hybridEl) {
            const ti = new vscode.TreeItem('Hybrid');
            ti.id = 'hybrid_item_id';
            return ti;
          }
          const ti = new vscode.TreeItem(undefined);
          ti.resourceUri = vscode.Uri.file('C:\\proj\\src\\fallback.rs');
          return ti;
        },
      });
      const items = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'iter2.tree' });
      assert.strictEqual(items.length, 2);
      assert.strictEqual(items[0].id, 'hybrid_item_id');
      assert.strictEqual(items[1].label, 'fallback.rs');
      emitter2.fire(hybridEl);
      const notif = treeCalls.find((e) => e.method === 'treeView.onDidChangeTreeData');
      assert.strictEqual(notif.params.elementIds[0], 'hybrid_item_id');
      disp.dispose();

      // TreeView DragAndDrop
      let droppedPayload = null;
      const tvDnd = vscode.window.createTreeView('dnd.tree', {
        dragAndDropController: {
          dragMimeTypes: ['text/plain'],
          dropMimeTypes: ['text/plain'],
          handleDrag(sources, dt) { dt.set('text/plain', sources.join(',')); },
          handleDrop(target, dt) { droppedPayload = dt.get('text/plain').value + '@' + target; },
        },
      });
      const dragData = await rpc.handleIncomingRequest('treeView.handleDrag', {
        viewId: 'dnd.tree',
        sourceElementIds: ['a', 'b'],
      });
      assert.strictEqual(dragData['text/plain'], 'a,b');
      await rpc.handleIncomingRequest('treeView.handleDrop', {
        viewId: 'dnd.tree',
        targetElementId: 'folder',
        dataTransfer: dragData,
      });
      assert.strictEqual(droppedPayload, 'a,b@folder');
      tvDnd.dispose();

      // TreeView reveal + metadata + selection revival
      const tvNode = { label: 'Item A' };
      const tv = vscode.window.createTreeView('m23.tree', {
        treeDataProvider: {
          getChildren: () => [tvNode],
          getTreeItem: (el) => new vscode.TreeItem(el.label),
        },
      });
      tv.title = 'My Tree';
      tv.description = 'desc';
      tv.message = 'Loading...';
      tv.badge = { value: 3, tooltip: '3 items' };
      const tvItems = await rpc.handleIncomingRequest('treeView.getChildren', { viewId: 'm23.tree' });
      await tv.reveal(tvNode, { select: true, focus: true });
      assert.ok(treeCalls.some((r) => r.method === 'treeView.reveal' && r.params.elementId === tvItems[0].id));
      let tvSelected = null;
      tv.onDidChangeSelection((e) => { tvSelected = e.selection; });
      rpc.dispatchNotification('treeView.onDidChangeSelection.m23.tree', { selection: [tvItems[0].id] });
      assert.strictEqual(tvSelected[0], tvNode);
      tv.dispose();
    } finally {
      rpc.call = savedCall;
    }
  });
});

describe('vscode.window prompts, editors, decorations, providers, and UI state', () => {
  test('prompts, cancellation, validateInput, interactive QuickPick/InputBox, dialogs, progress, and StatusBarMessage', async () => {
    const cancelSrc = new vscode.CancellationTokenSource();
    cancelSrc.cancel();
    assert.strictEqual(await vscode.window.showQuickPick(['a', 'b'], {}, cancelSrc.token), undefined);
    assert.strictEqual(await vscode.window.showInputBox({ prompt: 'name' }, cancelSrc.token), undefined);
    await vscode.window.showInformationMessage('info', 'OK');

    const savedCall = rpc.call;
    try {
      rpc.call = async () => null;
      assert.strictEqual(await vscode.window.showInformationMessage('hi', 'OK'), undefined);
      assert.strictEqual(await vscode.window.showWarningMessage('warn'), undefined);
      assert.strictEqual(await vscode.window.showErrorMessage('err'), undefined);
      assert.strictEqual(await vscode.window.showQuickPick(['a', 'b']), undefined);
      assert.strictEqual(await vscode.window.showInputBox({ prompt: 'p' }), undefined);

      rpc.call = async () => '';
      assert.strictEqual(await vscode.window.showInputBox({ prompt: 'empty' }), '');

      // Mid-flight cancel + validateInput + onDidSelectItem
      const cts = new vscode.CancellationTokenSource();
      let cancelledClientId = null;
      let validateRes = null;
      let selectedItemObserved = null;
      rpc.call = async (method, params) => {
        if (method === 'window.showInputBox') {
          assert.strictEqual(params.hasValidateInput, true);
          validateRes = await rpc.handleIncomingRequest('window.validateInput', {
            clientId: params.clientId,
            value: 'bad',
          });
          setTimeout(() => cts.cancel(), 5);
          return await new Promise((resolve) => setTimeout(() => resolve('late'), 50));
        }
        if (method === 'window.showQuickPick') {
          assert.strictEqual(params.hasOnDidSelectItem, true);
          rpc.dispatchNotification('window.quickPickDidSelectItem', {
            clientId: params.clientId,
            item: { label: 'Beta' },
          });
          return { label: 'Beta' };
        }
        if (method === 'window.cancelPrompt') {
          cancelledClientId = params.clientId;
          return { cancelled: true };
        }
        return null;
      };
      const midCancelRes = await vscode.window.showInputBox({
        validateInput: (v) => (v === 'bad' ? 'Too bad' : null),
      }, cts.token);
      assert.strictEqual(midCancelRes, undefined);
      assert.strictEqual(validateRes, 'Too bad');
      assert.ok(typeof cancelledClientId === 'string' && cancelledClientId.length > 0);

      const qpPick = await vscode.window.showQuickPick(['Alpha', 'Beta'], {
        onDidSelectItem: (item) => { selectedItemObserved = item; },
      });
      assert.strictEqual(qpPick, 'Beta');
      assert.strictEqual(selectedItemObserved, 'Beta');

      // Progress, dialogs, StatusBarMessage, createQuickPick, createInputBox
      const captured = [];
      rpc.call = async (method, params) => {
        captured.push({ method, params });
        if (method === 'window.showOpenDialog') return ['file:///picked/a.rs', 'file:///picked/b.rs'];
        if (method === 'window.showSaveDialog') return 'file:///saved/out.rs';
        if (method === 'window.showWorkspaceFolderPick') return { uri: 'file:///ws/one', name: 'one', index: 0 };
        return null;
      };

      const progResult = await vscode.window.withProgress(
        { location: vscode.ProgressLocation.Notification, title: 'Indexing', cancellable: true },
        async (progress, token) => {
          progress.report({ message: '50%', increment: 50 });
          assert.strictEqual(typeof token.onCancellationRequested, 'function');
          return 'indexed';
        }
      );
      assert.strictEqual(progResult, 'indexed');
      assert.ok(captured.some((r) => r.method === 'window.startProgress'));
      assert.ok(captured.some((r) => r.method === 'window.reportProgress' && r.params.increment === 50));
      assert.ok(captured.some((r) => r.method === 'window.endProgress'));

      const sbmDisp = vscode.window.setStatusBarMessage('Working...', 50);
      assert.ok(captured.some((r) => r.method === 'window.setStatusBarMessage' && r.params.text === 'Working...'));
      sbmDisp.dispose();
      assert.ok(captured.some((r) => r.method === 'window.clearStatusBarMessage'));

      const openedUris = await vscode.window.showOpenDialog({ canSelectMany: true });
      assert.strictEqual(openedUris.length, 2);
      assert.ok(openedUris[0] instanceof vscode.Uri);
      const savedUri = await vscode.window.showSaveDialog({ saveLabel: 'Export' });
      assert.ok(savedUri instanceof vscode.Uri && savedUri.path === '/saved/out.rs');
      const pickedFolder = await vscode.window.showWorkspaceFolderPick({ placeHolder: 'Pick folder' });
      assert.ok(pickedFolder.uri instanceof vscode.Uri && pickedFolder.name === 'one');

      const qp = vscode.window.createQuickPick();
      qp.title = 'Step Picker';
      qp.step = 1;
      qp.totalSteps = 2;
      qp.canSelectMany = true;
      qp.busy = true;
      qp.buttons = [vscode.QuickInputButtons.Back];
      const itemBtn = { iconPath: new vscode.ThemeIcon('trash'), tooltip: 'Remove' };
      qp.items = [
        { label: 'Group', kind: vscode.QuickPickItemKind.Separator },
        { label: 'Alpha', buttons: [itemBtn] },
      ];
      let qpAccepted = false;
      let qpBtnTriggered = false;
      let qpItemBtnTriggered = false;
      qp.onDidAccept(() => { qpAccepted = true; });
      qp.onDidTriggerButton(() => { qpBtnTriggered = true; });
      qp.onDidTriggerItemButton((e) => { qpItemBtnTriggered = e.item.label === 'Alpha' && e.button === itemBtn; });
      qp.show();
      rpc.dispatchNotification('window.quickInputEvent', { id: qp._id, event: 'didTriggerButton', buttonIndex: 0 });
      rpc.dispatchNotification('window.quickInputEvent', { id: qp._id, event: 'didTriggerItemButton', item: { label: 'Alpha' }, buttonIndex: 0 });
      rpc.dispatchNotification('window.quickInputEvent', { id: qp._id, event: 'didAccept', selectedItems: [{ label: 'Alpha' }] });
      assert.ok(qpBtnTriggered && qpItemBtnTriggered && qpAccepted && qp.selectedItems[0].label === 'Alpha');
      qp.dispose();

      const ib = vscode.window.createInputBox();
      ib.validationMessage = 'Too short';
      let ibVal = '';
      ib.onDidChangeValue((v) => { ibVal = v; });
      ib.show();
      rpc.dispatchNotification('window.quickInputEvent', { id: ib._id, event: 'didChangeValue', value: 'hello' });
      assert.strictEqual(ibVal, 'hello');
      assert.strictEqual(ib.value, 'hello');
      ib.dispose();
    } finally {
      rpc.call = savedCall;
    }
  });

  test('TextEditorProxy, decorations, edits, registerTextEditorCommand, window providers, tabGroups, theme, Pseudoterminal, and StatusBarItem', async () => {
    const savedCall = rpc.call;
    const captured = [];
    rpc.call = async (method, params) => {
      captured.push({ method, params });
      if (method === 'window.showTextDocument') {
        return {
          id: 'ed_1',
          document: {
            uri: params.uri,
            fileName: '/ws/demo.rs',
            languageId: 'rust',
            version: 1,
            text: 'fn a() {}\n',
            isDirty: false,
            isUntitled: false,
            eol: 1,
            lineCount: 2,
          },
          selection: { anchor: { line: 0, character: 0 }, active: { line: 0, character: 2 }, start: { line: 0, character: 0 }, end: { line: 0, character: 2 }, isReversed: false },
          viewColumn: vscode.ViewColumn.Two,
        };
      }
      if (method === 'window.insertSnippet') return true;
      if (method === 'window.setTextEditorEol') return true;
      if (method === 'workspace.applyEdit') return true;
      return null;
    };
    try {
      const activeChangedEvents = [];
      const activeSub = vscode.window.onDidChangeActiveTextEditor((ed) => activeChangedEvents.push(ed));
      const editor = await vscode.window.showTextDocument(vscode.Uri.file('/ws/demo.rs'), vscode.ViewColumn.Two);
      assert.strictEqual(editor.document.languageId, 'rust');
      assert.strictEqual(editor.viewColumn, vscode.ViewColumn.Two);
      assert.strictEqual(vscode.window.activeTextEditor.id, 'ed_1');
      assert.ok(vscode.window.visibleTextEditors.length >= 1);
      rpc.dispatchNotification('window.onDidChangeActiveTextEditor', {
        id: 'ed_2',
        document: { uri: 'file:///ws/b.rs', languageId: 'rust', text: 'x' },
      });
      assert.strictEqual(activeChangedEvents.length, 1);
      assert.strictEqual(activeChangedEvents[0].document.languageId, 'rust');
      activeSub.dispose();

      // Sync null clearing of activeTextEditor
      let syncEditor = { id: 'ed_sync', document: { uri: 'file:///a.rs', languageId: 'rust', text: 'a' } };
      rpc.setSyncHandler((method) => (method === 'window.getActiveTextEditor' ? syncEditor : undefined));
      assert.strictEqual(vscode.window.activeTextEditor.id, 'ed_sync');
      syncEditor = null;
      assert.strictEqual(vscode.window.activeTextEditor, undefined);
      rpc.setSyncHandler(null);

      // Decorations + TextEditor.edit + registerTextEditorCommand
      const decType = vscode.window.createTextEditorDecorationType({ backgroundColor: '#ff000033', isWholeLine: true });
      rpc.dispatchNotification('window.onDidChangeActiveTextEditor', {
        id: 'ed_m23',
        document: { uri: 'file:///proj/demo.ts', languageId: 'typescript', text: 'abc\ndef', version: 5 },
      });
      const actEd = vscode.window.activeTextEditor;
      actEd.setDecorations(decType, [{ range: new vscode.Range(0, 0, 0, 3), hoverMessage: 'Error here' }]);
      actEd.revealRange(new vscode.Range(1, 0, 1, 3), vscode.TextEditorRevealType.InCenter);
      await actEd.insertSnippet(new vscode.SnippetString('const $1 = $2;'));
      await actEd.edit((b) => { b.setEndOfLine(vscode.EndOfLine.CRLF); });
      assert.strictEqual(actEd.document.eol, vscode.EndOfLine.CRLF);

      const plainEditCountBefore = captured.filter((r) => r.method === 'workspace.applyEdit').length;
      const plainEditOk = await actEd.edit((b) => {
        b.insert({ line: 2, character: 4 }, 'ins');
        b.replace({ start: { line: 1, character: 0 }, end: { line: 1, character: 3 } }, 'rep');
        b.delete({ start: { line: 0, character: 1 }, end: { line: 0, character: 2 } });
      });
      assert.strictEqual(plainEditOk, true);
      const applyEditRpcs = captured.filter((r) => r.method === 'workspace.applyEdit');
      assert.strictEqual(applyEditRpcs.length, plainEditCountBefore + 1);
      const plainEdits = applyEditRpcs[applyEditRpcs.length - 1].params.edit.changes['file:///proj/demo.ts'];
      assert.strictEqual(plainEdits.length, 3);
      assert.strictEqual(plainEdits[0].range.start.line, 2);
      assert.strictEqual(plainEdits[0].range.start.character, 4);
      assert.strictEqual(plainEdits[0].range.end.line, 2);
      assert.strictEqual(plainEdits[0].range.end.character, 4);
      assert.strictEqual(plainEdits[0].newText, 'ins');
      assert.strictEqual(plainEdits[1].range.start.line, 1);
      assert.strictEqual(plainEdits[1].range.start.character, 0);
      assert.strictEqual(plainEdits[1].range.end.line, 1);
      assert.strictEqual(plainEdits[1].range.end.character, 3);
      assert.strictEqual(plainEdits[1].newText, 'rep');
      assert.strictEqual(plainEdits[2].range.start.line, 0);
      assert.strictEqual(plainEdits[2].range.start.character, 1);
      assert.strictEqual(plainEdits[2].range.end.line, 0);
      assert.strictEqual(plainEdits[2].range.end.character, 2);
      assert.strictEqual(plainEdits[2].newText, '');
      assert.ok(captured.some((r) => r.method === 'window.setTextEditorDecorations' && r.params.key === decType.key));
      assert.ok(captured.some((r) => r.method === 'window.revealTextEditorRange'));
      decType.dispose();

      const teCmdDisp = vscode.commands.registerTextEditorCommand('m23.edCmd', (ed, edit, tag) => {
        edit.insert(new vscode.Position(0, 0), tag);
        return ed.document.languageId + ':' + tag;
      });
      assert.strictEqual(await vscode.commands.executeCommand('m23.edCmd', '//hi'), 'typescript://hi');
      teCmdDisp.dispose();

      // Window providers
      let handledUriStr = '';
      const uriHDisp = vscode.window.registerUriHandler({ handleUri(u) { handledUriStr = u.toString(); } });
      await rpc.handleIncomingRequest('window.handleUri', { uri: 'rustcode://pub.ext/auth?code=99' });
      assert.strictEqual(handledUriStr, 'rustcode://pub.ext/auth?code=99');
      uriHDisp.dispose();

      const tlpDisp = vscode.window.registerTerminalLinkProvider({
        provideTerminalLinks: () => [new vscode.TerminalLink(0, 5, 'Open')],
        handleTerminalLink: () => 'opened',
      });
      const tppDisp = vscode.window.registerTerminalProfileProvider('my.shell', {
        provideTerminalProfile: () => new vscode.TerminalProfile({ name: 'MyShell' }),
      });
      const profRes = await rpc.handleIncomingRequest('window.provideTerminalProfile', { id: 'my.shell' });
      assert.strictEqual(profRes.options.name, 'MyShell');
      tlpDisp.dispose();
      tppDisp.dispose();

      const fdpDisp = vscode.window.registerFileDecorationProvider({
        provideFileDecoration: (u) => new vscode.FileDecoration('M', u.path),
      });
      const fdRes = await rpc.handleIncomingRequest('window.provideFileDecoration', { uri: 'file:///proj/demo.ts' });
      assert.strictEqual(fdRes.badge, 'M');
      fdpDisp.dispose();

      const wpsDisp = vscode.window.registerWebviewPanelSerializer('my.webview', {
        deserializeWebviewPanel(panel, state) {
          panel.webview.html = `<p>${state.restored}</p>`;
        },
      });
      const restoredWv = await rpc.handleIncomingRequest('window.deserializeWebviewPanel', {
        viewType: 'my.webview',
        state: { restored: 'ok' },
      });
      assert.strictEqual(restoredWv.html, '<p>ok</p>');
      wpsDisp.dispose();

      // activeColorTheme, window.state, tabGroups
      let themeChanged = null;
      const thDisp = vscode.window.onDidChangeActiveColorTheme((t) => { themeChanged = t.kind; });
      rpc.dispatchNotification('window.onDidChangeActiveColorTheme', { kind: vscode.ColorThemeKind.Light });
      assert.strictEqual(vscode.window.activeColorTheme.kind, vscode.ColorThemeKind.Light);
      assert.strictEqual(themeChanged, vscode.ColorThemeKind.Light);
      thDisp.dispose();

      let winFocused = true;
      const wsDisp = vscode.window.onDidChangeWindowState((s) => { winFocused = s.focused; });
      rpc.dispatchNotification('window.onDidChangeWindowState', { focused: false, active: false });
      assert.strictEqual(vscode.window.state.focused, false);
      assert.strictEqual(winFocused, false);
      wsDisp.dispose();

      rpc.dispatchNotification('window.onDidChangeTabGroups', {
        all: [{ isActive: true, viewColumn: 1, tabs: [{ id: 't1', label: 'demo.ts', isActive: true, input: { kind: 'text', uri: 'file:///proj/demo.ts' } }] }],
      });
      assert.strictEqual(vscode.window.tabGroups.activeTabGroup.tabs.length, 1);
      assert.ok(vscode.window.tabGroups.activeTabGroup.activeTab.input instanceof vscode.TabInputText);

      // Pseudoterminal + terminals + activeTerminal
      const ptyWriteEmitter = new vscode.EventEmitter();
      const ptyCloseEmitter = new vscode.EventEmitter();
      let ptyReceivedInput = '';
      const ptyTerm = vscode.window.createTerminal({
        name: 'CustomPty',
        pty: {
          onDidWrite: ptyWriteEmitter.event,
          onDidClose: ptyCloseEmitter.event,
          open() {},
          close() {},
          handleInput(data) { ptyReceivedInput += data; },
        },
      });
      assert.ok(vscode.window.terminals.includes(ptyTerm));
      assert.strictEqual(vscode.window.activeTerminal, ptyTerm);
      let termData = '';
      const wdDisp = vscode.window.onDidWriteTerminalData((e) => { termData += e.data; });
      ptyWriteEmitter.fire('hello pty');
      assert.strictEqual(termData, 'hello pty');
      await rpc.handleIncomingRequest('window.ptyHandleInput', { id: ptyTerm.id, data: 'ls\r' });
      assert.strictEqual(ptyReceivedInput, 'ls\r');
      ptyTerm.dispose();
      wdDisp.dispose();

      // StatusBarItem(id, alignment, priority) + color/backgroundColor/name
      const sb = vscode.window.createStatusBarItem('ext.sb', vscode.StatusBarAlignment.Right, 100);
      sb.name = 'Ext Status';
      sb.text = '$(check) OK';
      sb.color = new vscode.ThemeColor('statusBarItem.warningForeground');
      sb.backgroundColor = new vscode.ThemeColor('statusBarItem.warningBackground');
      sb.show();
      assert.strictEqual(sb.id, 'ext.sb');
      assert.ok(
        captured.some(
          (r) =>
            r.method === 'window.setStatusBarItem' &&
            r.params.id === 'ext.sb' &&
            r.params.backgroundColor &&
            r.params.backgroundColor.id === 'statusBarItem.warningBackground'
        )
      );
      sb.dispose();
    } finally {
      rpc.setSyncHandler(null);
      rpc.call = savedCall;
    }
  });
});

describe('vscode.commands registration, forwarding, and split-module disposal', () => {
  test('registerCommand, executeCommand (local & host arg forwarding), getCommands merge, and COMMAND_NOT_FOUND', async () => {
    let cmdRanWith = null;
    const cmdDisp = vscode.commands.registerCommand('m1.greet', (who) => {
      cmdRanWith = who;
      return 'hello ' + who;
    });
    try {
      const cmdOut = await rpc.handleIncomingRequest('commands.executeCommand', {
        command: 'm1.greet',
        args: ['rustcode'],
      });
      assert.strictEqual(cmdRanWith, 'rustcode');
      assert.strictEqual(cmdOut, 'hello rustcode');
      const cmdList = await vscode.commands.getCommands(true);
      assert.ok(Array.isArray(cmdList) && cmdList.includes('m1.greet'));
    } finally {
      cmdDisp.dispose();
    }

    const savedCall = rpc.call;
    try {
      const cmdDisp2 = vscode.commands.registerCommand('local.only', (x) => `local:${x}`);
      assert.strictEqual(typeof rpc.getCommandHandler('local.only'), 'function');
      rpc.call = async (method, params) => {
        if (method === 'commands.getCommands') return ['rust.builtin', '_internal'];
        if (method === 'commands.executeCommand') {
          return { forwardedCommand: params.command, forwardedArgs: params.args };
        }
        return null;
      };
      const merged = await vscode.commands.getCommands(true);
      assert.ok(merged.includes('local.only'));
      assert.ok(merged.includes('rust.builtin'));
      assert.ok(!merged.includes('_internal'));

      const hostCmdRes = await vscode.commands.executeCommand('rust.host.cmd', 'arg1', 2, { nested: true });
      assert.strictEqual(hostCmdRes.forwardedCommand, 'rust.host.cmd');
      assert.strictEqual(hostCmdRes.forwardedArgs.length, 3);
      assert.strictEqual(hostCmdRes.forwardedArgs[2].nested, true);
      cmdDisp2.dispose();
    } finally {
      rpc.call = savedCall;
    }

    await assert.rejects(
      () => rpc.handleIncomingRequest('commands.executeCommand', { command: 'no.such.cmd', args: [] }),
      (e) => e.code === 'COMMAND_NOT_FOUND'
    );
  });

  test('out-of-order disposal with same function ref, split module reload, and reverse split disposal', async () => {
    const savedCall = rpc.call;
    const commandsPath = require.resolve(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'commands.js'));
    const sentUnreg = [];
    rpc.call = async (method, params) => {
      if (method === 'commands.unregisterCommand') sentUnreg.push(params.command);
      return null;
    };
    try {
      const sameFn = () => 'same-ok';
      const d1 = vscode.commands.registerCommand('iter2.sameFn', sameFn);
      const d2 = vscode.commands.registerCommand('iter2.sameFn', sameFn);
      d1.dispose();
      assert.strictEqual(sentUnreg.length, 0);
      assert.strictEqual(await vscode.commands.executeCommand('iter2.sameFn'), 'same-ok');
      d2.dispose();
      assert.deepStrictEqual(sentUnreg, ['iter2.sameFn']);

      sentUnreg.length = 0;
      const dOld = vscode.commands.registerCommand('iter2.splitMod', () => 'old');
      delete require.cache[commandsPath];
      const commandsReloaded = require(commandsPath);
      const dNew = commandsReloaded.registerCommand('iter2.splitMod', () => 'new');
      dOld.dispose();
      assert.strictEqual(sentUnreg.length, 0);
      assert.strictEqual(await vscode.commands.executeCommand('iter2.splitMod'), 'new');
      dNew.dispose();
      assert.strictEqual(sentUnreg.length, 1);

      // Reverse split disposal: d2.dispose() must NOT fall back to Module 1 localCommands
      const execRoutedToRust = [];
      rpc.call = async (method, params) => {
        if (method === 'commands.getCommands') return ['rust.only'];
        if (method === 'commands.executeCommand') {
          execRoutedToRust.push(params.command);
          const err = new Error(`Command not found: ${params.command}`);
          err.code = 'COMMAND_NOT_FOUND';
          throw err;
        }
        return null;
      };
      const lowerCmds = require(commandsPath);
      const r1 = lowerCmds.registerCommand('iter3.reverseSplit', () => 'stale_lower');
      delete require.cache[commandsPath];
      const upperCmds = require(commandsPath);
      const r2 = upperCmds.registerCommand('iter3.reverseSplit', () => 'active_upper');
      r2.dispose();

      const listed = await lowerCmds.getCommands(false);
      assert.ok(!listed.includes('iter3.reverseSplit'));
      await assert.rejects(
        () => lowerCmds.executeCommand('iter3.reverseSplit'),
        (err) => err && err.code === 'COMMAND_NOT_FOUND'
      );
      assert.ok(execRoutedToRust.includes('iter3.reverseSplit'));
      r1.dispose();
    } finally {
      rpc.call = savedCall;
    }
  });
});
