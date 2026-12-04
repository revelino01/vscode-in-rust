// Test script for ext-host-js shim

const vscode = require('./vscode-api/index');
const EventEmitter = require('./node-compat/events');
const path = require('./node-compat/path');

console.log('[Test] Testing Position and Range...');
const p1 = new vscode.Position(1, 5);
const p2 = new vscode.Position(2, 0);
assert(p1.isBefore(p2), 'p1 should be before p2');
assert(!p1.isEqual(p2), 'p1 should not equal p2');

const range = new vscode.Range(p1, p2);
assert(!range.isEmpty, 'range should not be empty');
assert(!range.isSingleLine, 'range should not be single line');
assert(range.contains(new vscode.Position(1, 10)), 'range should contain (1, 10)');

console.log('[Test] Testing Uri...');
const uri = vscode.Uri.file('/path/to/file.rs');
assert(uri.fsPath === '/path/to/file.rs', 'Uri fsPath mismatch');

console.log('[Test] Testing EventEmitter...');
const ee = new EventEmitter();
let emitted = false;
ee.on('testEvent', (val) => {
  emitted = val;
});
ee.emit('testEvent', true);
assert(emitted === true, 'EventEmitter did not deliver event');

console.log('[Test] Testing Path shim...');
const expectedSep = process.platform === 'win32' ? '\\' : '/';
const expectedDelimiter = process.platform === 'win32' ? ';' : ':';
assert(path.sep === expectedSep, 'path.sep OS mismatch');
assert(path.delimiter === expectedDelimiter, 'path.delimiter OS mismatch');
assert(path.join('a', 'b', 'c.rs') === ['a', 'b', 'c.rs'].join(path.sep), 'path.join failed');
assert(path.posix.join('a', 'b', 'c.rs') === 'a/b/c.rs', 'path.posix.join failed');
assert(path.win32.join('a', 'b', 'c.rs') === 'a\\b\\c.rs', 'path.win32.join failed');
assert(path.basename('/a/b/c.rs') === 'c.rs', 'path.basename failed');
assert(path.extname('/a/b/c.rs') === '.rs', 'path.extname failed');

console.log('[Test] Testing vscode namespace APIs...');
assert(typeof vscode.commands.registerCommand === 'function');
assert(typeof vscode.window.showInformationMessage === 'function');
assert(typeof vscode.window.createOutputChannel === 'function');
assert(typeof vscode.window.createTerminal === 'function');
assert(typeof vscode.workspace.getConfiguration === 'function');
assert(typeof vscode.languages.registerCompletionItemProvider === 'function');
assert(typeof vscode.languages.registerDocumentFormattingEditProvider === 'function');
assert(typeof vscode.languages.registerCodeActionsProvider === 'function');
assert(typeof vscode.languages.format === 'function');
assert(typeof vscode.languages.codeAction === 'function');

console.log('[Test] Testing TextEdit, WorkspaceEdit, CodeAction...');
const edit1 = vscode.TextEdit.replace(range, 'replacement text');
assert(edit1.newText === 'replacement text', 'TextEdit newText mismatch');

const wsEdit = new vscode.WorkspaceEdit();
wsEdit.set(uri, [edit1]);
assert(wsEdit.has(uri), 'WorkspaceEdit should have uri');
assert(wsEdit.get(uri).length === 1, 'WorkspaceEdit get(uri) length mismatch');

const action = new vscode.CodeAction('Fix issue', vscode.CodeActionKind.QuickFix);
assert(action.title === 'Fix issue', 'CodeAction title mismatch');
assert(action.kind === vscode.CodeActionKind.QuickFix, 'CodeAction kind instance mismatch');
assert(action.kind.value === 'quickfix', 'CodeAction kind value mismatch');
action.edit = wsEdit;

console.log('[Test] Testing vscode.window OutputChannel and Terminal...');
const outChannel = vscode.window.createOutputChannel('RustCode Build', 'log');
assert(outChannel.name === 'RustCode Build', 'OutputChannel name mismatch');
outChannel.append('compiling ');
outChannel.appendLine('done');
outChannel.replace('replaced line\n');
outChannel.show(true);
outChannel.show(1, false);
outChannel.hide();
outChannel.clear();
outChannel.dispose();

const termHandle = vscode.window.createTerminal('Rust Shell');
assert(termHandle.name === 'Rust Shell', 'Terminal name mismatch');
termHandle.show(true);
termHandle.sendText('echo ok');
termHandle.dispose();

console.log('[Test] Testing vscode.notebooks API...');
const rpc = require('./rpc-bridge');
assert(vscode.NotebookCellKind.Markup === 1, 'NotebookCellKind.Markup mismatch');
assert(vscode.NotebookCellKind.Code === 2, 'NotebookCellKind.Code mismatch');
assert(typeof vscode.notebooks.registerNotebookSerializer === 'function');
assert(typeof vscode.notebooks.createNotebookController === 'function');
assert(typeof vscode.notebooks.createNotebookCellExecution === 'function');
assert(typeof vscode.notebooks.onDidOpenNotebookDocument === 'function');

const nbCell = new vscode.NotebookCellData(vscode.NotebookCellKind.Code, 'x = 1', 'python');
const nbData = new vscode.NotebookData([nbCell]);
assert(nbData.cells.length === 1, 'NotebookData cells length mismatch');

const outItem = vscode.NotebookCellOutputItem.text('hello');
const outItemJson = outItem.toJSON();
assert(outItemJson.mime === 'text/plain', 'NotebookCellOutputItem mime mismatch');
assert(Array.isArray(outItemJson.data) && outItemJson.data.length === 5, 'NotebookCellOutputItem data JSON mismatch');
const cellOutput = new vscode.NotebookCellOutput([outItem]);
assert(cellOutput.items.length === 1, 'NotebookCellOutput items length mismatch');

const nbRange = new vscode.NotebookRange(0, 2);
assert(!nbRange.isEmpty, 'NotebookRange should not be empty');
const nbEdit = vscode.NotebookEdit.replaceCells(nbRange, [nbCell]);
assert(nbEdit.newCells.length === 1, 'NotebookEdit newCells mismatch');

const serDisp = vscode.notebooks.registerNotebookSerializer('jupyter-notebook', {
  deserializeNotebook(bytes) {
    return new vscode.NotebookData([
      new vscode.NotebookCellData(vscode.NotebookCellKind.Code, String(bytes.length), 'python'),
    ]);
  },
  serializeNotebook(data) {
    return new Uint8Array([data.cells.length]);
  },
});

let executedCount = 0;
let executedCells = [];
const ctrl = vscode.notebooks.createNotebookController('pure-rust', 'jupyter-notebook', 'Pure Rust', (cells) => {
  executedCount += cells.length;
  executedCells = cells;
});
const exec = ctrl.createNotebookCellExecution({ index: 0, notebookUri: 'file:///demo.ipynb' });
exec.start(100);
exec.replaceOutput(cellOutput);
exec.end(true, 200);

(async () => {
  const deser = await rpc.handleIncomingRequest('notebooks.deserializeNotebook', {
    notebookType: 'jupyter-notebook',
    content: 'abc',
  });
  assert(deser.cells.length === 1 && deser.cells[0].value === '3', 'deserializeNotebook RPC failed');

  const ser = await rpc.handleIncomingRequest('notebooks.serializeNotebook', {
    notebookType: 'jupyter-notebook',
    data: deser,
  });
  assert(Array.isArray(ser) && ser[0] === 1, 'serializeNotebook RPC failed');

  await rpc.handleIncomingRequest('notebooks.executeCells', {
    controllerId: 'pure-rust',
    cells: [nbCell],
    cellIndices: [3],
    notebook: { uri: 'file:///demo.ipynb' },
  });
  assert(executedCount === 1, 'executeCells RPC failed');
  assert(executedCells[0].index === 3, 'executeCells did not set the cell index');
  assert(executedCells[0].notebookUri === 'file:///demo.ipynb', 'executeCells did not set the notebook');
  assert(executedCells[0].document.getText() === 'x = 1', 'executeCells did not provide the document');

  let interrupted = '';
  ctrl.interruptHandler = (notebook) => {
    interrupted = notebook.uri;
  };
  await rpc.handleIncomingRequest('notebooks.interruptExecution', {
    controllerId: 'pure-rust',
    notebook: { uri: 'file:///demo.ipynb' },
  });
  assert(interrupted === 'file:///demo.ipynb', 'interruptExecution did not reach the controller');

  ctrl.dispose();
  serDisp.dispose();

  console.log('[Test] Testing vscode.EventEmitter...');
  const vsEmitter = new vscode.EventEmitter();
  const vsReceived = [];
  const vsDisposables = [];
  const vsSub = vsEmitter.event(function (val) {
    vsReceived.push(this.prefix + ':' + val);
  }, { prefix: 'ok' }, vsDisposables);
  assert(vsDisposables.length === 1, 'EventEmitter should push to disposables');
  vsEmitter.fire('one');
  vsSub.dispose();
  vsEmitter.fire('two');
  assert(vsReceived.length === 1 && vsReceived[0] === 'ok:one', 'vscode.EventEmitter failed');
  vsEmitter.dispose();

  const siblingEmitter = new vscode.EventEmitter();
  const siblingLog = [];
  let secondSub = null;
  siblingEmitter.event(function (val) {
    siblingLog.push(this + ':' + val);
    if (secondSub) secondSub.dispose();
  }, 0);
  secondSub = siblingEmitter.event((val) => {
    siblingLog.push('second:' + val);
  });
  siblingEmitter.fire('x');
  assert(siblingLog.length === 1 && siblingLog[0] === '0:x', 'EventEmitter falsy thisArgs or sibling dispose failed');
  siblingEmitter.dispose();

  console.log('[Test] Testing vscode.scm API...');
  const sc = vscode.scm.createSourceControl('git', 'Git', vscode.Uri.file('/workspace'));
  sc.inputBox.value = 'feat: test';
  sc.quickDiffProvider = {
    provideOriginalResource(docUri) {
      return vscode.Uri.parse('git:' + docUri);
    },
  };
  const scGroup = sc.createResourceGroup('workingTree', 'Changes');
  scGroup.resourceStates = [{ resourceUri: vscode.Uri.file('/workspace/main.rs') }];
  assert(vscode.scm.inputBox.value === 'feat: test', 'scm.inputBox mismatch');
  const origRes = await rpc.handleIncomingRequest('scm.provideOriginalResource', {
    providerId: 'git',
    uri: 'file:///workspace/main.rs',
  });
  assert(origRes && origRes.scheme === 'git', 'scm.provideOriginalResource RPC failed');
  const acceptNullRes = await rpc.handleIncomingRequest('scm.acceptInput', {
    providerId: 'git',
    value: null,
  });
  assert(sc.inputBox.value === 'feat: test' && acceptNullRes && acceptNullRes.value === 'feat: test', 'scm.acceptInput with null must preserve inputBox.value');
  scGroup.dispose();
  sc.dispose();

  console.log('[Test] Testing vscode.debug API...');
  const dbgCfgDisp = vscode.debug.registerDebugConfigurationProvider('lldb', {
    provideDebugConfigurations() {
      return [{ type: 'lldb', name: 'Launch', request: 'launch' }];
    },
    resolveDebugConfiguration(_folder, config) {
      return { ...config, stopOnEntry: true };
    },
  });
  const dbgFactoryDisp = vscode.debug.registerDebugAdapterDescriptorFactory('lldb', {
    createDebugAdapterDescriptor() {
      return new vscode.DebugAdapterExecutable('lldb-vscode', ['--port', '0']);
    },
  });
  const sbp = new vscode.SourceBreakpoint({
    uri: vscode.Uri.file('/workspace/main.rs'),
    range: new vscode.Range(10, 0, 10, 0),
  });
  const fbp = new vscode.FunctionBreakpoint('main');
  vscode.debug.addBreakpoints([sbp, fbp]);
  assert(vscode.debug.breakpoints.length === 2, 'debug.breakpoints length mismatch');
  const resolvedCfg = await rpc.handleIncomingRequest('debug.resolveDebugConfiguration', {
    debugType: 'lldb',
    debugConfiguration: { type: 'lldb', name: 'Launch', request: 'launch' },
  });
  assert(resolvedCfg && resolvedCfg.stopOnEntry === true, 'debug.resolveDebugConfiguration failed');
  const adapterDesc = await rpc.handleIncomingRequest('debug.createDebugAdapterDescriptor', {
    debugType: 'lldb',
    session: { id: 'dbg_1', type: 'lldb', name: 'Launch' },
  });
  assert(adapterDesc && adapterDesc.command === 'lldb-vscode', 'debug.createDebugAdapterDescriptor failed');
  vscode.debug.removeBreakpoints([sbp, fbp]);
  assert(vscode.debug.breakpoints.length === 0, 'debug.removeBreakpoints failed');
  dbgFactoryDisp.dispose();
  dbgCfgDisp.dispose();

  console.log('[Test] Testing vscode.tasks API...');
  const cargoTask = new vscode.Task(
    { type: 'cargo', command: 'test' },
    vscode.TaskScope.Workspace,
    'cargo test',
    'cargo',
    new vscode.ShellExecution('cargo test')
  );
  cargoTask.group = vscode.TaskGroup.Build;
  const taskDisp = vscode.tasks.registerTaskProvider('cargo', {
    provideTasks() {
      return [cargoTask];
    },
    resolveTask(t) {
      return t;
    },
  });
  const providedTasks = await rpc.handleIncomingRequest('tasks.provideTasks', { taskType: 'cargo' });
  assert(Array.isArray(providedTasks) && providedTasks.length === 1, 'tasks.provideTasks failed');
  const resolvedTask = await rpc.handleIncomingRequest('tasks.resolveTask', {
    taskType: 'cargo',
    task: cargoTask,
  });
  assert(resolvedTask && resolvedTask.name === 'cargo test', 'tasks.resolveTask failed');
  taskDisp.dispose();

  console.log('[Test] Testing vscode.tests API...');
  const testCtrl = vscode.tests.createTestController('rust-tests', 'Rust Tests');
  const testItem = testCtrl.createTestItem('unit_1', 'test_one', vscode.Uri.file('/workspace/lib.rs'));
  testCtrl.items.replace([testItem]);
  assert(testItem.toJSON().parent === undefined, 'TestItem.toJSON must strip parent');
  let testsRan = 0;
  const runProfile = testCtrl.createRunProfile(
    'Run',
    vscode.TestRunProfileKind.Run,
    (request) => {
      const run = testCtrl.createTestRun(request, 'Quick Run', true);
      run.started(testItem);
      run.passed(testItem, 12);
      run.end();
      testsRan += 1;
    },
    true
  );
  await rpc.handleIncomingRequest('tests.runTests', {
    controllerId: 'rust-tests',
    request: { profileId: runProfile.id },
  });
  assert(testsRan === 1, 'tests.runTests failed');
  runProfile.dispose();
  testCtrl.dispose();

  console.log('[Test] Testing vscode.authentication API...');
  const authSessions = [{ id: 'sess_1', accessToken: 'tok_123', account: { id: 'u1', label: 'dev' }, scopes: ['read'] }];
  const authDisp = vscode.authentication.registerAuthenticationProvider('github', 'GitHub', {
    getSessions() {
      return authSessions;
    },
    createSession(scopes) {
      return { id: 'sess_2', accessToken: 'tok_new', account: { id: 'u1', label: 'dev' }, scopes };
    },
    removeSession() {
      return true;
    },
  });
  const gotSessions = await rpc.handleIncomingRequest('authentication.getSessions', {
    providerId: 'github',
    scopes: ['read'],
  });
  assert(Array.isArray(gotSessions) && gotSessions.length === 1, 'authentication.getSessions failed');
  const createdSession = await rpc.handleIncomingRequest('authentication.createSession', {
    providerId: 'github',
    scopes: ['repo'],
  });
  assert(createdSession && createdSession.id === 'sess_2', 'authentication.createSession failed');
  const removedSession = await rpc.handleIncomingRequest('authentication.removeSession', {
    providerId: 'github',
    sessionId: 'sess_2',
  });
  assert(removedSession === true, 'authentication.removeSession failed');
  let crossTypeFailed = false;
  try {
    await rpc.invokeProvider('SourceControl', 'github', 'provideOriginalResource');
  } catch (err) {
    crossTypeFailed = String(err && err.message ? err.message : err).indexOf('Provider not found: SourceControl:github') !== -1;
  }
  assert(crossTypeFailed, 'invokeProvider must not collide across provider types');
  authDisp.dispose();

  console.log('[Test] Testing vscode.window Webview & Custom Editors...');
  assert(typeof vscode.window.createWebviewPanel === 'function', 'createWebviewPanel missing');
  assert(typeof vscode.window.registerCustomEditorProvider === 'function', 'registerCustomEditorProvider missing');
  const wvPanel = vscode.window.createWebviewPanel('catCoding', 'Cat Coding', 1, { enableScripts: true });
  wvPanel.webview.html = '<h1>Meow</h1>';
  assert(wvPanel.webview.html === '<h1>Meow</h1>', 'webview html mismatch');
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
  const resolvedTextCustom = await rpc.handleIncomingRequest('window.resolveCustomEditor', {
    viewType: 'catEdit.catScratch',
    uri: 'file:///demo.cscratch',
    panelId: 'ce_1',
    text: 'hello scratch',
  });
  assert(resolvedTextCustom && resolvedTextCustom.resolved === true, 'resolveCustomTextEditor failed');
  assert(resolvedTextCustom.html === '<p>hello scratch</p>', 'resolveCustomTextEditor html mismatch');
  textCustomDisp.dispose();

  let customDocSaved = false;
  let customDocSavedAs = false;
  let customDocReverted = false;
  let customDocBackedUp = false;
  const binCustomDisp = vscode.window.registerCustomEditorProvider(
    'catEdit.hexViewer',
    {
      openCustomDocument(docUri) {
        return { uri: docUri, dispose() {} };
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
  await rpc.handleIncomingRequest('window.openCustomDocument', {
    viewType: 'catEdit.hexViewer',
    uri: 'file:///demo.bin',
  });
  const resolvedBinCustom = await rpc.handleIncomingRequest('window.resolveCustomEditor', {
    viewType: 'catEdit.hexViewer',
    uri: 'file:///demo.bin',
    panelId: 'ce_2',
  });
  assert(resolvedBinCustom && resolvedBinCustom.resolved === true, 'resolveCustomEditor failed');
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
  assert(customDocSaved && customDocSavedAs && customDocReverted && customDocBackedUp, 'CustomEditor lifecycle hooks failed');
  assert(backupRes && backupRes.id === 'backup_1', 'backupCustomDocument failed');
  binCustomDisp.dispose();

  console.log('[Test] Testing M1 TreeDataProvider, Window, Workspace, Commands, Env, Extensions, FS...');
  assert(vscode.TreeItemCollapsibleState.None === 0, 'TreeItemCollapsibleState.None mismatch');
  assert(vscode.TreeItemCollapsibleState.Collapsed === 1, 'TreeItemCollapsibleState.Collapsed mismatch');
  assert(vscode.TreeItemCollapsibleState.Expanded === 2, 'TreeItemCollapsibleState.Expanded mismatch');
  assert(vscode.ConfigurationTarget.Global === 1, 'ConfigurationTarget.Global mismatch');
  assert(vscode.ConfigurationTarget.Workspace === 2, 'ConfigurationTarget.Workspace mismatch');
  assert(vscode.ConfigurationTarget.WorkspaceFolder === 3, 'ConfigurationTarget.WorkspaceFolder mismatch');
  assert(vscode.EndOfLine.LF === 1 && vscode.EndOfLine.CRLF === 2, 'EndOfLine mismatch');

  const sampleTreeItem = new vscode.TreeItem('src', vscode.TreeItemCollapsibleState.Collapsed);
  sampleTreeItem.id = 'node_src';
  sampleTreeItem.contextValue = 'folder';
  assert(sampleTreeItem.label === 'src' && sampleTreeItem.collapsibleState === 1, 'TreeItem constructor mismatch');

  const treeDisp = vscode.window.registerTreeDataProvider('m1.treeView', {
    getTreeItem(el) {
      return el;
    },
    getChildren(el) {
      if (!el) {
        return [sampleTreeItem];
      }
      const child = new vscode.TreeItem(vscode.Uri.file('/workspace/src/main.rs'));
      child.id = 'node_main';
      return [child];
    },
  });
  const rootTreeItems = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'm1.treeView' });
  assert(Array.isArray(rootTreeItems) && rootTreeItems.length === 1 && rootTreeItems[0].label === 'src', 'treeView.getChildren root failed');
  const childTreeItems = await rpc.handleIncomingRequest('TreeDataProvider.getChildren', {
    providerId: 'm1.treeView',
    element: 'node_src',
  });
  assert(Array.isArray(childTreeItems) && childTreeItems.length === 1 && childTreeItems[0].label === 'main.rs', 'TreeDataProvider.getChildren child failed');
  const tvHandle = vscode.window.createTreeView('m1.treeViewHandle', {
    treeDataProvider: { getTreeItem: (e) => e, getChildren: () => [] },
  });
  assert(tvHandle.viewId === 'm1.treeViewHandle', 'createTreeView viewId mismatch');
  tvHandle.dispose();
  treeDisp.dispose();

  const cancelSrc = new vscode.CancellationTokenSource();
  cancelSrc.cancel();
  const qpCancelled = await vscode.window.showQuickPick(['a', 'b'], {}, cancelSrc.token);
  assert(qpCancelled === undefined, 'showQuickPick with cancelled token must return undefined');
  const ibCancelled = await vscode.window.showInputBox({ prompt: 'name' }, cancelSrc.token);
  assert(ibCancelled === undefined, 'showInputBox with cancelled token must return undefined');
  await vscode.window.showInformationMessage('M1 info', 'OK');

  const wsCfg = vscode.workspace.getConfiguration('editor');
  wsCfg._data = { fontSize: 14, minimap: { enabled: true }, 'files.exclude': { '**/.git': true } };
  assert(wsCfg.get('minimap.enabled') === true, 'WorkspaceConfiguration nested get failed');
  assert(wsCfg.has('minimap.enabled') === true, 'WorkspaceConfiguration nested has failed');
  assert(wsCfg.get('missing.key', 42) === 42, 'WorkspaceConfiguration defaultValue failed');
  assert(wsCfg.inspect('fontSize').key === 'editor.fontSize', 'WorkspaceConfiguration inspect key mismatch');
  await vscode.workspace.openTextDocument('/workspace/main.rs');

  let cmdRanWith = null;
  const cmdDisp = vscode.commands.registerCommand('m1.greet', (who) => {
    cmdRanWith = who;
    return 'hello ' + who;
  });
  const cmdOut = await rpc.handleIncomingRequest('commands.executeCommand', {
    command: 'm1.greet',
    args: ['rustcode'],
  });
  assert(cmdRanWith === 'rustcode' && cmdOut === 'hello rustcode', 'commands.executeCommand incoming failed');
  const cmdList = await vscode.commands.getCommands(true);
  assert(Array.isArray(cmdList) && cmdList.includes('m1.greet'), 'commands.getCommands headless fallback failed');
  cmdDisp.dispose();

  await vscode.env.clipboard.writeText('clip-m1');
  await vscode.env.clipboard.readText();
  await vscode.env.openExternal(vscode.Uri.parse('https://rustcode.dev'));
  await vscode.env.openExternal('https://rustcode.dev/docs');
  const invalidExtOpen = await vscode.env.openExternal(null);
  assert(invalidExtOpen === false, 'env.openExternal(null) must resolve false');

  vscode.extensions._setAll([
    {
      id: 'RustCode.sample',
      extensionPath: '/ext/sample',
      isActive: false,
      packageJSON: { name: 'sample', publisher: 'RustCode' },
      extensionKind: 1,
    },
  ]);
  const foundExt = vscode.extensions.getExtension('rustcode.sample');
  assert(foundExt && foundExt.id === 'RustCode.sample' && foundExt.extensionUri.fsPath === '/ext/sample', 'extensions.getExtension case-insensitive failed');

  const nodeFs = require('./node-compat/fs');
  assert(typeof nodeFs.promises.readFile === 'function' && typeof nodeFs.promises.stat === 'function', 'node-compat/fs missing methods');
  await nodeFs.promises.stat('/tmp/nonexistent');

  const winUri = vscode.Uri.file('C:\\workspace\\src\\lib.rs');
  assert(winUri.path === '/C:/workspace/src/lib.rs', 'Uri.file Windows path normalization failed: ' + winUri.path);
  assert(winUri.toString() === 'file:///C:/workspace/src/lib.rs', 'Uri.file Windows toString failed: ' + winUri.toString());
  assert(winUri.fsPath === 'C:\\workspace\\src\\lib.rs', 'Uri.file Windows fsPath failed: ' + winUri.fsPath);

  const parsedWinUri = vscode.Uri.parse('file:///C:/workspace/src/lib.rs');
  assert(parsedWinUri.fsPath === 'C:\\workspace\\src\\lib.rs', 'Uri.parse Windows fsPath failed: ' + parsedWinUri.fsPath);

  const uncUri = vscode.Uri.file('\\\\server\\share\\dir\\app.rs');
  assert(uncUri.toString() === 'file://server/share/dir/app.rs', 'Uri.file UNC toString failed: ' + uncUri.toString());
  assert(uncUri.fsPath === '\\\\server\\share\\dir\\app.rs', 'Uri.file UNC fsPath failed: ' + uncUri.fsPath);

  const winTreeItem = new vscode.TreeItem(winUri);
  assert(winTreeItem.label === 'lib.rs', 'TreeItem Windows path basename extraction failed');

  // rpc-bridge normalizeTreeItem with plain object resourceUri (no TreeItem constructor)
  const winTreeDisp = vscode.window.registerTreeDataProvider('m1.winTree', {
    getTreeItem: (el) => el,
    getChildren: () => [{ resourceUri: { fsPath: 'C:\\workspace\\src\\main.rs' } }],
  });
  const winItems = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'm1.winTree' });
  assert(Array.isArray(winItems) && winItems.length === 1 && winItems[0].label === 'main.rs', 'rpc-bridge normalizeTreeItem Windows backslash basename failed');
  winTreeDisp.dispose();

  // workspace.openTextDocument must treat C:\... as a file path, NOT a `c:` URI scheme
  let capturedOpenPayload = null;
  const origRpcCall = rpc.call;
  rpc.call = async (method, params) => {
    if (method === 'workspace.openTextDocument') {
      capturedOpenPayload = params;
      return null;
    }
    return origRpcCall.call(rpc, method, params);
  };
  try {
    await vscode.workspace.openTextDocument('C:\\workspace\\src\\main.rs');
    assert(
      capturedOpenPayload && capturedOpenPayload.uri === 'file:///C:/workspace/src/main.rs',
      'workspace.openTextDocument misparsed Windows drive path: ' + JSON.stringify(capturedOpenPayload)
    );
    await vscode.workspace.openTextDocument('untitled:Untitled-1');
    assert(
      capturedOpenPayload && capturedOpenPayload.uri === 'untitled://Untitled-1' || capturedOpenPayload.uri === 'untitled:Untitled-1',
      'workspace.openTextDocument broke untitled URI: ' + JSON.stringify(capturedOpenPayload)
    );
  } finally {
    rpc.call = origRpcCall;
  }

  // node-compat/path Windows & POSIX flavor support
  assert(path.win32.sep === '\\' && path.win32.delimiter === ';', 'path.win32 sep/delimiter failed');
  assert(path.posix.sep === '/' && path.posix.delimiter === ':', 'path.posix sep/delimiter failed');
  assert(path.win32.basename('C:\\workspace\\src\\lib.rs') === 'lib.rs', 'path.win32.basename failed');
  assert(path.win32.dirname('C:\\workspace\\src\\lib.rs') === 'C:\\workspace\\src', 'path.win32.dirname failed');
  assert(path.win32.dirname('C:\\lib.rs') === 'C:\\', 'path.win32.dirname root failed');
  assert(path.win32.extname('C:\\workspace\\src\\lib.rs') === '.rs', 'path.win32.extname failed');
  assert(path.win32.isAbsolute('C:\\workspace\\src\\lib.rs') === true, 'path.win32.isAbsolute failed');
  assert(path.win32.isAbsolute('C:relative.rs') === false, 'path.win32.isAbsolute drive-relative failed');
  assert(path.win32.normalize('C:\\workspace\\src\\..\\lib.rs') === 'C:\\workspace\\lib.rs', 'path.win32.normalize failed');
  assert(path.win32.resolve('C:\\workspace\\src', '../lib.rs') === 'C:\\workspace\\lib.rs', 'path.win32.resolve failed');
  assert(path.win32.relative('C:\\workspace\\src', 'C:\\workspace\\tests\\a.rs') === '..\\tests\\a.rs', 'path.win32.relative failed');
  assert(path.posix.dirname('/a/b/c.rs') === '/a/b', 'path.posix.dirname failed');
  assert(path.posix.isAbsolute('C:\\a') === false, 'path.posix.isAbsolute Windows path must be false');
  assert(path.posix.relative('/a/b', '/a/c/d.rs') === '../c/d.rs', 'path.posix.relative failed');
  const parsedPosix = path.posix.parse('/a/b/file.txt');
  assert(parsedPosix.dir === '/a/b' && parsedPosix.name === 'file' && parsedPosix.ext === '.txt', 'path.posix.parse failed');
  assert(path.posix.format(parsedPosix) === '/a/b/file.txt', 'path.posix.format failed');
  const parsedWin = path.win32.parse('C:\\a\\b\\file.txt');
  assert(parsedWin.root === 'C:\\' && parsedWin.dir === 'C:\\a\\b' && parsedWin.base === 'file.txt', 'path.win32.parse failed');
  assert(path.win32.format(parsedWin) === 'C:\\a\\b\\file.txt', 'path.win32.format failed');

  // Differential parity tests against Node.js built-in require('path')
  const nodeBuiltinPath = require('path');
  const diffCases = [
    ['win32', 'dirname', ['C:/']],
    ['win32', 'parse', ['C:/']],
    ['win32', 'format', [path.win32.parse('C:/')]],
    ['win32', 'extname', ['C:..']],
    ['win32', 'parse', ['C:..']],
    ['win32', 'extname', ['.']],
    ['win32', 'extname', ['..']],
    ['win32', 'parse', ['.']],
    ['win32', 'parse', ['..']],
    ['win32', 'parse', ['.gitignore']],
    ['win32', 'format', [path.win32.parse('.gitignore')]],
    ['win32', 'parse', ['./.gitignore']],
    ['win32', 'dirname', ['\\\\server\\share']],
    ['win32', 'basename', ['\\\\server\\share']],
    ['win32', 'basename', ['\\\\server\\share\\']],
    ['win32', 'parse', ['\\\\server\\share']],
    ['win32', 'format', [path.win32.parse('\\\\server\\share')]],
    ['win32', 'dirname', ['//server/share/dir/file.txt']],
    ['win32', 'parse', ['//server/share/dir/file.txt']],
    ['win32', 'format', [path.win32.parse('//server/share/dir/file.txt')]],
    ['win32', 'relative', ['\\\\server\\share1\\a', '\\\\server\\share2\\b']],
    ['win32', 'relative', ['\\\\server1\\share\\a', '\\\\server2\\share\\b']],
    ['posix', 'extname', ['.']],
    ['posix', 'extname', ['..']],
    ['posix', 'parse', ['.']],
    ['posix', 'parse', ['..']],
    ['posix', 'parse', ['.gitignore']],
    ['posix', 'format', [path.posix.parse('.gitignore')]],
    ['posix', 'parse', ['./.gitignore']],
    ['posix', 'parse', ['./']],
    ['posix', 'dirname', ['/a/../b/']],
    ['posix', 'parse', ['/a/../b/']],
    ['posix', 'format', [path.posix.parse('/a/../b/')]],
    ['posix', 'dirname', ['a//b/']],
  ];
  if (process.platform === 'win32') {
    diffCases.push(['win32', 'resolve', ['C:foo']]);
    diffCases.push(['win32', 'resolve', ['c:foo']]);
    diffCases.push(['win32', 'resolve', ['D:../foo']]);
  }
  for (const [flavor, method, args] of diffCases) {
    const actual = JSON.stringify(path[flavor][method](...args));
    const expected = JSON.stringify(nodeBuiltinPath[flavor][method](...args));
    assert(
      actual === expected,
      `path.${flavor}.${method}(${JSON.stringify(args)}) mismatch: actual=${actual} expected=${expected}`
    );
  }

  console.log('[Test] Testing node-compat/fs APIs (mocked RPC + sync + callbacks + encodings)...');
  const savedCall = rpc.call;
  const fsRpcLog = [];
  rpc.call = async (method, params) => {
    fsRpcLog.push({ method, params });
    if (method === 'fs.readdir' && params.withFileTypes) {
      return [
        { name: 'dirA', isFile: false, isDirectory: true, isSymbolicLink: false },
        { name: 'fileB.txt', isFile: true, isDirectory: false, isSymbolicLink: false },
        { name: 'linkC', isFile: false, isDirectory: false, isSymbolicLink: true },
      ];
    }
    if (method === 'fs.mkdir') {
      return { created: true, path: params.path, firstCreated: params.options && params.options.recursive ? '/tmp/first' : null };
    }
    if (method === 'fs.readFile') {
      if (params.path === '/missing') {
        return { error: { code: 'ENOENT', message: 'no such file' } };
      }
      if (params.encoding === null) {
        return [104, 101, 108, 108, 111]; // "hello"
      }
      return 'hello';
    }
    if (method === 'fs.writeFile' || method === 'fs.access' || method === 'fs.rm' || method === 'fs.rename' || method === 'fs.copyFile' || method === 'fs.unlink') {
      return { ok: true };
    }
    return null;
  };
  try {
    const dirents = await nodeFs.promises.readdir('/demo', { withFileTypes: true });
    assert(dirents.length === 3 && dirents[0] instanceof nodeFs.Dirent, 'readdir withFileTypes must return Dirent instances');
    assert(dirents[0].name === 'dirA' && dirents[0].isDirectory() && !dirents[0].isFile(), 'Dirent dir check failed');
    assert(dirents[1].isFile() && !dirents[1].isDirectory(), 'Dirent file check failed');
    assert(dirents[2].isSymbolicLink() && !dirents[2].isFile() && !dirents[2].isDirectory(), 'Dirent symlink check failed');

    const mkRec = await nodeFs.promises.mkdir('/tmp/first/second', { recursive: true });
    assert(mkRec === '/tmp/first', 'mkdir recursive must return firstCreated');
    const mkNonRec = await nodeFs.promises.mkdir('/tmp/single');
    assert(mkNonRec === undefined, 'mkdir non-recursive must return undefined');

    await nodeFs.promises.writeFile('/enc/b64.txt', Buffer.from('hello').toString('base64'), 'base64');
    const lastWrite = fsRpcLog[fsRpcLog.length - 1];
    assert(Array.isArray(lastWrite.params.data) && lastWrite.params.data.join(',') === '104,101,108,108,111', 'writeFile base64 encoding failed');

    const b64Read = await nodeFs.promises.readFile('/enc/b64.txt', 'base64');
    assert(b64Read === Buffer.from('hello').toString('base64'), 'readFile base64 decoding failed');
    const hexRead = await nodeFs.promises.readFile('/enc/b64.txt', { encoding: 'hex' });
    assert(hexRead === '68656c6c6f', 'readFile hex decoding failed');
    const bufRead = await nodeFs.promises.readFile('/enc/b64.txt', null);
    assert(bufRead instanceof Uint8Array && bufRead.length === 5, 'readFile binary failed');

    let caughtCode = null;
    try {
      await nodeFs.promises.readFile('/missing');
    } catch (e) {
      caughtCode = e.code;
    }
    assert(caughtCode === 'ENOENT', 'unwrapResult error code propagation failed');

    assert((await nodeFs.promises.access('/a', nodeFs.constants.R_OK)) === undefined, 'access must resolve undefined');
    assert((await nodeFs.promises.rm('/a', { recursive: true, force: true })) === undefined, 'rm must resolve undefined');
    assert((await nodeFs.promises.rename('/a', '/b')) === undefined, 'rename must resolve undefined');
    assert((await nodeFs.promises.copyFile('/a', '/b', nodeFs.constants.COPYFILE_EXCL)) === undefined, 'copyFile must resolve undefined');

    await new Promise((resolve, reject) => {
      nodeFs.writeFile('/cb/test.txt', '6869', 'hex', (err) => {
        if (err) return reject(err);
        const w = fsRpcLog[fsRpcLog.length - 1];
        assert(Array.isArray(w.params.data) && w.params.data[0] === 0x68 && w.params.data[1] === 0x69, 'callback writeFile options dropped');
        resolve();
      });
    });

    rpc.setSyncHandler((method, params) => {
      if (method === 'fs.stat') {
        return params.path === '/exists' ? { size: 4, isFile: true, isDirectory: false, isSymbolicLink: false } : { error: { code: 'ENOENT', message: 'missing' } };
      }
      if (method === 'fs.readFile') {
        return 'sync-ok';
      }
      if (method === 'fs.mkdir') {
        return { created: true, path: params.path, firstCreated: '/sync-first' };
      }
      if (method === 'fs.readdir') {
        return [{ name: 's.txt', isFile: true, isDirectory: false, isSymbolicLink: false }];
      }
      return { ok: true };
    });
    assert(nodeFs.existsSync('/exists') === true, 'existsSync true failed');
    assert(nodeFs.existsSync('/nope') === false, 'existsSync false failed');
    assert(nodeFs.readFileSync('/exists', 'utf8') === 'sync-ok', 'readFileSync failed');
    assert(nodeFs.mkdirSync('/sync-first/a', { recursive: true }) === '/sync-first', 'mkdirSync failed');
    assert(nodeFs.readdirSync('/d', { withFileTypes: true })[0].isFile() === true, 'readdirSync withFileTypes failed');
    assert(nodeFs.statSync('/exists').size === 4, 'statSync failed');
    nodeFs.writeFileSync('/w', 'abc', 'utf8');
    nodeFs.accessSync('/exists', nodeFs.constants.F_OK);
    nodeFs.copyFileSync('/a', '/b', nodeFs.constants.COPYFILE_EXCL);
    nodeFs.renameSync('/a', '/b');
    nodeFs.rmSync('/b', { recursive: true });
    nodeFs.unlinkSync('/c');

    // Callback safety: omitted/non-function callbacks on readFile/writeFile must not throw
    nodeFs.readFile('/exists', 'utf8');
    nodeFs.readFile('/missing', 'utf8', null);
    nodeFs.writeFile('/w', 'abc', 'utf8');
    nodeFs.writeFile('/w', 'abc', undefined, 'not-a-fn');
  } finally {
    rpc.setSyncHandler(null);
    rpc.call = savedCall;
  }

  console.log('[Test] Testing rpc-bridge live stdio transport (PassThrough streams)...');
  const { PassThrough } = require('stream');
  for (const wireFormat of ['content-length', 'newline-json']) {
    const clientIn = new PassThrough();
    const clientOut = new PassThrough();
    const hostChunks = [];
    clientOut.on('data', (chunk) => hostChunks.push(chunk));

    rpc.startStdioTransport({ input: clientIn, output: clientOut, format: wireFormat, redirectConsole: false });
    try {
      assert(rpc.isLiveStdioMode() === true, 'isLiveStdioMode should be true');
      assert(nodeFs.existsSync('/any') === false, 'existsSync in live stdio without sync op must return false');
      let syncErrCode = null;
      try {
        nodeFs.readFileSync('/any');
      } catch (e) {
        syncErrCode = e.code;
      }
      assert(syncErrCode === 'ENOSYS', 'readFileSync in live stdio without sync op must throw ENOSYS');

      // Send an incoming ping request split into arbitrary 3-byte chunks (testing UTF-8 framing)
      const pingMsg = JSON.stringify({
        type: 'request',
        id: 77,
        method: 'extHost.ping',
        params: { greeting: 'こんにちは 🚀' },
      });
      const frameBuf = wireFormat === 'newline-json'
        ? Buffer.from(pingMsg + '\n', 'utf8')
        : Buffer.concat([
          Buffer.from('Content-Length: ' + Buffer.byteLength(pingMsg, 'utf8') + '\r\n\r\n', 'ascii'),
          Buffer.from(pingMsg, 'utf8'),
        ]);
      for (let off = 0; off < frameBuf.length; off += 3) {
        clientIn.write(frameBuf.subarray(off, off + 3));
      }

      // Wait briefly for async response frame
      await new Promise((r) => setTimeout(r, 20));
      const rawOut = Buffer.concat(hostChunks).toString('utf8');
      assert(rawOut.includes('"pong":true') && rawOut.includes('こんにちは 🚀'), 'Stdio ping response mismatch: ' + rawOut);

      // Test outbound rpc.call + structured error rejection
      const callPromise = rpc.call('fs.readFile', { path: 'missing.txt' });
      await new Promise((r) => setTimeout(r, 10));
      const allOut = Buffer.concat(hostChunks).toString('utf8');
      const idxReq = allOut.indexOf('"fs.readFile"');
      assert(idxReq !== -1, 'Outbound request not written to stdio');
      const reqMatch = allOut.slice(Math.max(0, idxReq - 40), idxReq + 40).match(/"id":(\d+)/);
      assert(reqMatch, 'Missing id in outbound request');
      const outReqId = Number(reqMatch[1]);
      const errRespJson = JSON.stringify({
        type: 'response',
        id: outReqId,
        result: null,
        error: { code: 'ENOENT', message: 'missing file over stdio' },
      });
      const errFrame = wireFormat === 'newline-json'
        ? Buffer.from(errRespJson + '\n', 'utf8')
        : Buffer.concat([
          Buffer.from('Content-Length: ' + Buffer.byteLength(errRespJson, 'utf8') + '\r\n\r\n', 'ascii'),
          Buffer.from(errRespJson, 'utf8'),
        ]);
      clientIn.write(errFrame);
      let rejectedCode = null;
      try {
        await callPromise;
      } catch (e) {
        rejectedCode = e.code;
      }
      assert(rejectedCode === 'ENOENT', 'rpc.call structured error rejection failed');
    } finally {
      rpc.stopStdioTransport();
      assert(rpc.isLiveStdioMode() === false, 'isLiveStdioMode should be false after stop');
    }
  }

  console.log('[Test] Testing rpc-bridge globalThis singleton sharing across module reloads / drive-case...');
  {
    const bridgeResolved = require.resolve('./rpc-bridge.js');
    const clientIn = new PassThrough();
    const clientOut = new PassThrough();
    rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
    try {
      const savedCacheEntry = require.cache[bridgeResolved];
      delete require.cache[bridgeResolved];
      let rpcAlt = require('./rpc-bridge.js');
      try {
        assert(rpcAlt.isLiveStdioMode() === true, 'Re-evaluated rpc-bridge must share active stdioTransport');
        rpc.registerCommandHandler('singleton.cmd', (v) => v + 1);
        assert(rpcAlt.hasCommandHandler('singleton.cmd') === true, 'Re-evaluated rpc-bridge must share commandHandlers');

        if (process.platform === 'win32') {
          const lowerDrivePath = bridgeResolved.replace(/^[A-Za-z]:/, (m) => m.toLowerCase());
          const upperDrivePath = bridgeResolved.replace(/^[A-Za-z]:/, (m) => m.toUpperCase());
          const rpcLower = require(lowerDrivePath);
          const rpcUpper = require(upperDrivePath);
          assert(rpcLower.isLiveStdioMode() === true && rpcUpper.isLiveStdioMode() === true, 'Windows drive-case require must share stdioTransport');
          assert(rpcLower.hasCommandHandler('singleton.cmd') && rpcUpper.hasCommandHandler('singleton.cmd'), 'Windows drive-case require must share commandHandlers');
          delete require.cache[lowerDrivePath];
          delete require.cache[upperDrivePath];
        }
      } finally {
        rpc.unregisterCommandHandler('singleton.cmd');
        require.cache[bridgeResolved] = savedCacheEntry;
      }
    } finally {
      rpc.stopStdioTransport();
    }
  }

  console.log('[Test] Testing M1.2 F4-core fireAndForget safety & commands parity...');
  {
    let unhandledCount = 0;
    const onUnhandled = () => { unhandledCount++; };
    process.on('unhandledRejection', onUnhandled);
    const clientIn = new PassThrough();
    const clientOut = new PassThrough();
    rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
    try {
      const cmdDisp = vscode.commands.registerCommand('m12.localOnly', (x) => `local:${x}`);
      assert(typeof rpc.getCommandHandler('m12.localOnly') === 'function', 'getCommandHandler missing');
      const cmds = await Promise.race([
        vscode.commands.getCommands(true),
        new Promise((r) => setTimeout(() => r(null), 50)),
      ]);
      // Even before Rust responds or when mocked null, localCommands should be merged if resolved
      const savedCall2 = rpc.call;
      rpc.call = async () => ['rust.builtin', '_internal'];
      try {
        const merged = await vscode.commands.getCommands(true);
        assert(merged.includes('m12.localOnly'), 'getCommands must merge localCommands');
        assert(merged.includes('rust.builtin'), 'getCommands must keep Rust commands');
        assert(!merged.includes('_internal'), 'getCommands(true) must filter _internal');
      } finally {
        rpc.call = savedCall2;
      }

      // Exercise fire-and-forget APIs across namespaces right before stopStdioTransport()
      const sb = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 1);
      sb.text = 'M1.2';
      sb.show();
      sb.hide();
      sb.dispose();
      const ch = vscode.window.createOutputChannel('M12Chan');
      ch.appendLine('line');
      ch.clear();
      ch.dispose();
      const term = vscode.window.createTerminal('M12Term');
      term.sendText('echo hi');
      term.dispose();
      const diags = vscode.languages.createDiagnosticCollection('m12');
      diags.set(vscode.Uri.file('/a.rs'), []);
      diags.dispose();
      const sc = vscode.scm.createSourceControl('m12scm', 'M12');
      const grp = sc.createResourceGroup('g1', 'G1');
      grp.resourceStates = [];
      sc.dispose();
      const tc = vscode.tests.createTestController('m12test', 'M12T');
      const run = tc.createTestRun(undefined, 'r1');
      run.end();
      tc.dispose();
      const dbgDisp = vscode.debug.registerDebugConfigurationProvider('node', {});
      dbgDisp.dispose();
      const taskDisp = vscode.tasks.registerTaskProvider('shell', {});
      taskDisp.dispose();
      const serDisp = vscode.notebooks.registerNotebookSerializer('nb', {});
      serDisp.dispose();
      const authDisp = vscode.authentication.registerAuthenticationProvider('gh', 'GH', {});
      authDisp.dispose();
      cmdDisp.dispose();
    } finally {
      rpc.stopStdioTransport();
    }
    await new Promise((r) => setTimeout(r, 20));
    process.off('unhandledRejection', onUnhandled);
    assert(unhandledCount === 0, `Expected 0 unhandledRejections, got ${unhandledCount}`);

    let notFoundErrCode = null;
    try {
      await rpc.handleIncomingRequest('commands.executeCommand', { command: 'no.such.cmd', args: [] });
    } catch (e) {
      notFoundErrCode = e.code;
    }
    assert(notFoundErrCode === 'COMMAND_NOT_FOUND', `Expected COMMAND_NOT_FOUND, got ${notFoundErrCode}`);
  }

  console.log('[Test] Testing M1.2 F5 window prompts, editors, and TreeDataProvider synthetic handles...');
  {
    const savedCall = rpc.call;
    try {
      // null -> undefined for show*Message, showQuickPick, showInputBox; "" preserved for showInputBox
      rpc.call = async () => null;
      assert((await vscode.window.showInformationMessage('hi', 'OK')) === undefined, 'showInformationMessage null->undefined');
      assert((await vscode.window.showWarningMessage('warn')) === undefined, 'showWarningMessage null->undefined');
      assert((await vscode.window.showErrorMessage('err')) === undefined, 'showErrorMessage null->undefined');
      assert((await vscode.window.showQuickPick(['a', 'b'])) === undefined, 'showQuickPick null->undefined');
      assert((await vscode.window.showInputBox({ prompt: 'p' })) === undefined, 'showInputBox null->undefined');

      rpc.call = async () => '';
      assert((await vscode.window.showInputBox({ prompt: 'empty' })) === '', 'showInputBox empty string must be preserved');

      // Mid-flight CancellationToken + validateInput + onDidSelectItem
      const cts = new vscode.CancellationTokenSource();
      let cancelledClientId = null;
      let validateRes = null;
      let selectedItemObserved = null;
      rpc.call = async (method, params) => {
        if (method === 'window.showInputBox') {
          assert(params.hasValidateInput === true, 'hasValidateInput must be true');
          validateRes = await rpc.handleIncomingRequest('window.validateInput', {
            clientId: params.clientId,
            value: 'bad',
          });
          setTimeout(() => cts.cancel(), 5);
          return await new Promise((resolve) => setTimeout(() => resolve('late'), 50));
        }
        if (method === 'window.showQuickPick') {
          assert(params.hasOnDidSelectItem === true, 'hasOnDidSelectItem must be true');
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
      assert(midCancelRes === undefined, 'mid-flight cancelled showInputBox must resolve undefined');
      assert(validateRes === 'Too bad', 'validateInput callback failed');
      assert(typeof cancelledClientId === 'string' && cancelledClientId.length > 0, 'window.cancelPrompt not sent');

      const qpPick = await vscode.window.showQuickPick(['Alpha', 'Beta'], {
        onDidSelectItem: (item) => { selectedItemObserved = item; },
      });
      assert(qpPick === 'Beta', 'showQuickPick string label resolution failed');
      assert(selectedItemObserved === 'Beta', 'onDidSelectItem must unwrap string label');

      // TextEditorProxy, showTextDocument, activeTextEditor, visibleTextEditors
      const activeChangedEvents = [];
      const activeSub = vscode.window.onDidChangeActiveTextEditor((ed) => activeChangedEvents.push(ed));
      rpc.call = async (method, params) => {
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
        return null;
      };
      const editor = await vscode.window.showTextDocument(vscode.Uri.file('/ws/demo.rs'), vscode.ViewColumn.Two);
      assert(editor && editor.document.languageId === 'rust', 'showTextDocument must return TextEditorProxy');
      assert(editor.viewColumn === vscode.ViewColumn.Two, 'editor.viewColumn mismatch');
      assert(vscode.window.activeTextEditor && vscode.window.activeTextEditor.id === 'ed_1', 'activeTextEditor not updated');
      assert(vscode.window.visibleTextEditors.length >= 1, 'visibleTextEditors not updated');
      rpc.dispatchNotification('window.onDidChangeActiveTextEditor', {
        id: 'ed_2',
        document: { uri: 'file:///ws/b.rs', languageId: 'rust', text: 'x' },
      });
      assert(activeChangedEvents.length === 1 && activeChangedEvents[0].document.languageId === 'rust', 'onDidChangeActiveTextEditor wrapper failed');
      activeSub.dispose();

      // TreeDataProvider synthetic handles without .id + onDidChangeTreeData + dispose()
      const treeCalls = [];
      rpc.call = async (method, params) => {
        treeCalls.push({ method, params });
        return { ok: true };
      };
      const emitter = new vscode.EventEmitter();
      const objA = { name: 'FolderA', children: [{ name: 'Child1' }] };
      const treeView = vscode.window.createTreeView('m12.tree', {
        treeDataProvider: {
          onDidChangeTreeData: emitter.event,
          getTreeItem(el) {
            const ti = new vscode.TreeItem(el.name, el.children ? vscode.TreeItemCollapsibleState.Collapsed : vscode.TreeItemCollapsibleState.None);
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
      assert(rootItems.length === 1 && typeof rootItems[0].id === 'string' && rootItems[0].id.startsWith('__rustcode_tree_m12.tree_'), 'synthetic tree handle missing');
      assert(typeof rootItems[0].resourceUri === 'string' && rootItems[0].resourceUri.includes('file.rs'), 'resourceUri missing on normalized TreeItem');
      const childItems = await rpc.handleIncomingRequest('treeView.getChildren', { providerId: 'm12.tree', element: rootItems[0].id });
      assert(childItems.length === 1 && childItems[0].label === 'Child1', 'synthetic tree handle child expansion failed');
      const resolvedItem = await rpc.handleIncomingRequest('treeView.resolveTreeItem', { providerId: 'm12.tree', element: rootItems[0].id });
      assert(resolvedItem.tooltip === 'Resolved Tooltip', 'resolveTreeItem failed');

      emitter.fire(objA);
      const changeCall = treeCalls.find((c) => c.method === 'treeView.onDidChangeTreeData');
      assert(changeCall && changeCall.params.elementIds[0] === rootItems[0].id, 'onDidChangeTreeData failed to map element to synthetic handle');
      treeView.dispose();
      const callsBefore = treeCalls.length;
      emitter.fire();
      assert(treeCalls.length === callsBefore, 'treeView.dispose() must unsubscribe onDidChangeTreeData');
    } finally {
      rpc.call = savedCall;
    }
  }

  console.log('[Test] Testing M1.2 F6 workspace folders, config cache, CRLF TextDocumentProxy, Uri, fs...');
  {
    // Uri.parse Windows drive path & percent-decoding fsPath
    const winUri = vscode.Uri.parse('C:\\Users\\Alice\\my file.rs');
    assert(winUri.scheme === 'file', 'Uri.parse must treat C:\\... as file scheme, got ' + winUri.scheme);
    assert(winUri.fsPath === 'C:\\Users\\Alice\\my file.rs', 'Uri.parse fsPath mismatch: ' + winUri.fsPath);
    const pctWin = vscode.Uri.parse('file:///C:/my%20dir/100%25.rs');
    assert(pctWin.fsPath === 'C:\\my dir\\100%.rs', 'Uri.fsPath percent-decode mismatch: ' + pctWin.fsPath);
    const pctPosix = vscode.Uri.parse('file:///tmp/my%20file.rs');
    assert(pctPosix.fsPath === '/tmp/my file.rs', 'POSIX Uri.fsPath percent-decode mismatch: ' + pctPosix.fsPath);

    // Workspace folders + getWorkspaceFolder + asRelativePath + onDidChangeWorkspaceFolders
    const wsEvents = [];
    const wsSub = vscode.workspace.onDidChangeWorkspaceFolders((e) => wsEvents.push(e));
    rpc.dispatchNotification('workspace.onDidChangeWorkspaceFolders', {
      folders: [
        { uri: 'file:///C:/Work/App', name: 'App', path: 'C:\\Work\\App', index: 0 },
        { uri: 'file:///C:/Work/Lib', name: 'Lib', path: 'C:\\Work\\Lib', index: 1 },
      ],
    });
    assert(vscode.workspace.workspaceFolders.length === 2, 'workspaceFolders hydration failed');
    assert(vscode.workspace.rootPath === 'C:\\Work\\App', 'rootPath mismatch: ' + vscode.workspace.rootPath);
    const foundFolder = vscode.workspace.getWorkspaceFolder(vscode.Uri.parse('file:///c:/work/lib/src/index.ts'));
    assert(foundFolder && foundFolder.name === 'Lib', 'getWorkspaceFolder case-insensitive Windows match failed');
    assert(vscode.workspace.asRelativePath('C:\\Work\\Lib\\src\\index.ts') === 'Lib/src/index.ts', 'asRelativePath multi-root failed');
    assert(vscode.workspace.asRelativePath('C:\\Work\\Lib\\src\\index.ts', false) === 'src/index.ts', 'asRelativePath includeWorkspaceFolder=false failed');
    assert(wsEvents.length === 1 && wsEvents[0].added.length === 2, 'onDidChangeWorkspaceFolders event failed');
    wsSub.dispose();

    // onDidChangeConfiguration + affectsConfiguration + WorkspaceConfiguration.update() refresh
    const cfgEvents = [];
    const cfgSub = vscode.workspace.onDidChangeConfiguration((e) => cfgEvents.push(e));
    rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
      affectedKeys: ['editor.tabSize'],
      config: { editor: { tabSize: 2, fontSize: 16 } },
    });
    assert(cfgEvents.length === 1 && cfgEvents[0].affectsConfiguration('editor.tabSize') === true, 'affectsConfiguration exact match failed');
    assert(cfgEvents[0].affectsConfiguration('editor') === true, 'affectsConfiguration parent section failed');
    assert(cfgEvents[0].affectsConfiguration('files.autoSave') === false, 'affectsConfiguration unrelated section should be false');
    assert(vscode.workspace.getConfiguration('editor').get('tabSize') === 2, 'cached getConfiguration failed');
    cfgSub.dispose();

    const savedCall = rpc.call;
    try {
      rpc.call = async (method) => {
        if (method === 'workspace.updateConfiguration') return { updated: true, key: 'editor.tabSize' };
        if (method === 'workspace.getConfiguration') return { tabSize: 8, fontSize: 16 };
        if (method === 'workspace.saveTextDocument') return true;
        if (method === 'workspace.findFiles') return ['file:///C:/Work/App/src/main.rs'];
        if (method === 'fs.stat') return { size: 12, isFile: true, isDirectory: false, isSymbolicLink: false, mtimeMs: 100 };
        if (method === 'fs.readdir') return [{ name: 'a.rs', isFile: true, isDirectory: false, isSymbolicLink: false }];
        return null;
      };
      const edCfg = vscode.workspace.getConfiguration('editor');
      await edCfg.update('tabSize', 8, vscode.ConfigurationTarget.Workspace);
      assert(edCfg.get('tabSize') === 8, 'WorkspaceConfiguration.update must refresh local _data');

      // TextDocumentProxy CRLF getText / offsetAt / positionAt / validatePosition / validateRange / save
      const crlfDoc = new vscode.workspace._TextDocumentProxy({
        uri: 'file:///C:/Work/App/crlf.txt',
        text: 'alpha\r\nbeta\r\ngamma',
        eol: vscode.EndOfLine.CRLF,
        isDirty: true,
      });
      assert(crlfDoc.lineCount === 3, 'CRLF lineCount mismatch');
      assert(crlfDoc.lineAt(0).text === 'alpha', 'lineAt(0) must strip \\r');
      assert(crlfDoc.getText(new vscode.Range(0, 0, 0, 99)) === 'alpha', 'CRLF single-line getText leaked \\r: ' + JSON.stringify(crlfDoc.getText(new vscode.Range(0, 0, 0, 99))));
      assert(crlfDoc.getText(new vscode.Range(0, 2, 1, 2)) === 'pha\r\nbe', 'CRLF multi-line getText mismatch');
      assert(crlfDoc.offsetAt(new vscode.Position(1, 0)) === 7, 'CRLF offsetAt line 1 mismatch');
      assert(crlfDoc.positionAt(7).line === 1 && crlfDoc.positionAt(7).character === 0, 'CRLF positionAt(7) mismatch');
      assert(crlfDoc.positionAt(6).line === 0 && crlfDoc.positionAt(6).character === 5, 'CRLF positionAt mid-CRLF clamp mismatch');
      assert((await crlfDoc.save()) === true && crlfDoc.isDirty === false, 'TextDocumentProxy.save failed');

      // findFiles + workspace.fs
      const foundUris = await vscode.workspace.findFiles('**/*.rs');
      assert(foundUris.length === 1 && foundUris[0] instanceof vscode.Uri, 'findFiles must return Uri[]');
      const st = await vscode.workspace.fs.stat(vscode.Uri.file('/a.rs'));
      assert((st.type & vscode.FileType.File) !== 0 && st.size === 12, 'workspace.fs.stat failed');
      const dirEntries = await vscode.workspace.fs.readDirectory(vscode.Uri.file('/'));
      assert(dirEntries[0][0] === 'a.rs' && (dirEntries[0][1] & vscode.FileType.File) !== 0, 'workspace.fs.readDirectory failed');
    } finally {
      rpc.call = savedCall;
    }
  }

  console.log('[Test] Testing M1.2 F7 env.refresh, UIKind, extensions.activate, require("vscode")...');
  {
    const fs = require('fs');
    const os = require('os');
    const nodePath = require('path');
    assert(vscode.UIKind.Desktop === 1 && vscode.UIKind.Web === 2, 'UIKind enum mismatch');

    const savedCall = rpc.call;
    const tempExtDir = fs.mkdtempSync(nodePath.join(os.tmpdir(), 'rustcode_ext_js_'));
    try {
      fs.writeFileSync(
        nodePath.join(tempExtDir, 'ext.js'),
        `const vs = require('vscode');\nexports.activate = (ctx) => ({ ok: true, extId: ctx.extension.id, hasUiKind: vs.UIKind.Desktop === 1 });\n`
      );

      rpc.call = async (method) => {
        if (method === 'env.getEnvironment') {
          return {
            appName: 'RustCode',
            appRoot: tempExtDir,
            appHost: 'desktop',
            language: 'en',
            machineId: 'm1',
            sessionId: 's1',
            shell: '/bin/bash',
            uriScheme: 'rustcode',
            uiKind: 1,
          };
        }
        if (method === 'extensions.activate') {
          return { activated: true, id: 'RustCode.temp-js-ext' };
        }
        return null;
      };

      await vscode.env.refresh();
      assert(vscode.env.appRoot === tempExtDir, 'env.refresh did not hydrate appRoot');
      assert(vscode.env.shell === '/bin/bash' && vscode.env.uriScheme === 'rustcode', 'env.refresh fields mismatch');

      vscode.extensions._setAll([
        {
          id: 'RustCode.temp-js-ext',
          extensionPath: tempExtDir,
          isActive: false,
          packageJSON: { name: 'temp-js-ext', publisher: 'RustCode', main: './ext.js' },
          extensionKind: 1,
        },
      ]);
      // Case-insensitive lookup by both canonical ID and short manifest name
      assert(vscode.extensions.getExtension('rustcode.temp-js-ext') !== undefined, 'getExtension by id failed');
      const byShort = vscode.extensions.getExtension('TEMP-JS-EXT');
      assert(byShort !== undefined && byShort.id === 'RustCode.temp-js-ext', 'getExtension by short name failed');

      const exportsObj = await byShort.activate();
      assert(exportsObj && exportsObj.ok === true && exportsObj.hasUiKind === true, 'ext.activate() did not run module activate with require("vscode")');
      assert(byShort.isActive === true, 'ext.isActive must be true after activate()');

      // _setAll during onDidChange must preserve exports
      rpc.dispatchNotification('extensions.onDidChange', [
        {
          id: 'RustCode.temp-js-ext',
          extensionPath: tempExtDir,
          isActive: true,
          packageJSON: { name: 'temp-js-ext', publisher: 'RustCode', main: './ext.js' },
          extensionKind: 1,
        },
      ]);
      assert(vscode.extensions.getExtension('rustcode.temp-js-ext').exports.ok === true, 'onDidChange wiped ext.exports');

      // Test handleIncomingRequest('extensions.activate') on unmodified sample hello-world extension
      const helloPath = nodePath.resolve(__dirname, '..', 'resources', 'sample-extensions', 'hello-world');
      const helloPkg = JSON.parse(fs.readFileSync(nodePath.join(helloPath, 'package.json'), 'utf8'));
      const actHostRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'rustcode.sample-hello-world',
        extensionPath: helloPath,
        packageJSON: helloPkg,
      });
      assert(actHostRes && actHostRes.activated === true, 'extensions.activate host request failed for hello-world');
      assert(rpc.hasCommandHandler('sample.helloWorld'), 'hello-world sample.helloWorld command was not registered');
    } finally {
      rpc.call = savedCall;
      fs.rmSync(tempExtDir, { recursive: true, force: true });
    }
  }

  console.log('[Test] Testing M1.2 Iteration 2 fixes (notebooks/tasks shutdown, token commands, TreeItem.id, Uri %, scope, activeTextEditor, openTextDocument)...');
  {
    const { PassThrough } = require('stream');

    // 1. Fire-and-forget rejection storm on stopStdioTransport() in notebooks.js & tasks.js
    const unhandled = [];
    const onUnhandled = (reason) => unhandled.push(reason);
    process.on('unhandledRejection', onUnhandled);
    const savedCallStorm = rpc.call;
    try {
      const clientIn = new PassThrough();
      const clientOut = new PassThrough();
      rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });

      const nbCtrl = vscode.notebooks.createNotebookController('storm-ctrl', 'jupyter-notebook', 'Storm');
      const nbExec = nbCtrl.createNotebookCellExecution({ index: 0, notebookUri: 'file:///storm.ipynb' });
      const nbDoc = { uri: vscode.Uri.parse('file:///storm.ipynb') };
      const out = new vscode.NotebookCellOutput([vscode.NotebookCellOutputItem.text('hi')]);

      // Call executeTask while transport responds with task ack, then call all 7 methods unawaited before stopStdioTransport()
      const taskPromise = vscode.tasks.executeTask(new vscode.Task({ type: 'shell' }, vscode.TaskScope.Workspace, 't', 's'));
      // Respond to tasks.executeTask request id=1
      await new Promise((r) => setImmediate(r));
      const ackMsg = JSON.stringify({ type: 'response', id: 1, result: { started: true } });
      const ackFrame = `Content-Length: ${Buffer.byteLength(ackMsg, 'utf8')}\r\n\r\n${ackMsg}`;
      clientIn.write(ackFrame);
      const taskExec = await taskPromise;

      nbExec.start();
      nbExec.end(true);
      nbExec.clearOutput();
      nbExec.replaceOutput(out);
      nbExec.appendOutput(out);
      nbCtrl.updateNotebookAffinity(nbDoc, 1);
      taskExec.terminate();

      rpc.stopStdioTransport();
      await new Promise((r) => setTimeout(r, 30));
      assert(unhandled.length === 0, 'Expected 0 unhandledRejections on stopStdioTransport, got ' + unhandled.length);
      nbCtrl.dispose();
    } finally {
      process.off('unhandledRejection', onUnhandled);
      rpc.stopStdioTransport();
      rpc.call = savedCallStorm;
    }

    // 2. commands.registerCommand out-of-order disposal with same function ref & split module instance
    {
      const savedCallCmd = rpc.call;
      const savedNotify = rpc.notify;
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
        assert(sentUnreg.length === 0, 'Disposing old registration with same fn ref must not unregister newer one');
        assert((await vscode.commands.executeCommand('iter2.sameFn')) === 'same-ok', 'Newer handler must still execute');
        d2.dispose();
        assert(sentUnreg.length === 1 && sentUnreg[0] === 'iter2.sameFn', 'Disposing active registration must unregister');

        sentUnreg.length = 0;
        const commandsPath = require.resolve('./vscode-api/commands');
        const dOld = vscode.commands.registerCommand('iter2.splitMod', () => 'old');
        delete require.cache[commandsPath];
        const commandsReloaded = require('./vscode-api/commands');
        const dNew = commandsReloaded.registerCommand('iter2.splitMod', () => 'new');
        dOld.dispose();
        assert(sentUnreg.length === 0, 'Split module old disposable must not unregister newer handler');
        assert((await vscode.commands.executeCommand('iter2.splitMod')) === 'new', 'executeCommand must invoke latest shared handler');
        dNew.dispose();
        assert(sentUnreg.length === 1, 'Active split module disposable must unregister');
      } finally {
        rpc.call = savedCallCmd;
        rpc.notify = savedNotify;
      }
    }

    // 3. TreeDataProvider onDidChangeTreeData(el) when .id is on TreeItem + TreeItem(undefined) resourceUri fallback
    {
      const savedCallTree = rpc.call;
      const treeEvents = [];
      rpc.call = async (method, params) => {
        treeEvents.push({ method, params });
        return null;
      };
      try {
        const emitter = new vscode.EventEmitter();
        const hybridEl = { name: 'Hybrid' };
        const fallbackEl = { name: 'Fallback' };
        const disp = vscode.window.registerTreeDataProvider('iter2.tree', {
          onDidChangeTreeData: emitter.event,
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
        assert(items.length === 2, 'Expected 2 tree items');
        assert(items[0].id === 'hybrid_item_id', 'Expected explicit TreeItem.id');
        assert(items[1].label === 'fallback.rs', 'TreeItem(undefined) + resourceUri fallback failed: ' + items[1].label);

        emitter.fire(hybridEl);
        const notif = treeEvents.find((e) => e.method === 'treeView.onDidChangeTreeData');
        assert(notif && notif.params.elementIds[0] === 'hybrid_item_id', 'onDidChangeTreeData failed to resolve TreeItem.id');
        disp.dispose();
      } finally {
        rpc.call = savedCallTree;
      }
    }

    // 4. Uri.toString() query/fragment & literal % roundtrip
    {
      const qfUri = vscode.Uri.parse('https://example.com/docs?q=1&b=2#sec');
      assert(qfUri.query === 'q=1&b=2', 'Uri.query mismatch: ' + qfUri.query);
      assert(qfUri.fragment === 'sec', 'Uri.fragment mismatch: ' + qfUri.fragment);
      assert(qfUri.toString() === 'https://example.com/docs?q=1&b=2#sec', 'Uri.toString dropped query/fragment: ' + qfUri.toString());

      const roundtrip = vscode.Uri.parse(vscode.Uri.parse('C:\\my file%.rs').toString()).fsPath;
      assert(roundtrip === 'C:\\my file%.rs', 'Uri literal % roundtrip failed: ' + roundtrip);
      assert(vscode.Uri.parse('file:///C:/my%20file%25.rs').fsPath === 'C:\\my file%.rs', 'Encoded %25 fsPath failed');
      assert(vscode.Uri.parse('file:///c%3A/my%20file%25.rs').fsPath === 'c:\\my file%.rs', 'Encoded drive %3A fsPath failed');
      assert(vscode.Uri.parse('file:///C:/my%20file%.rs').fsPath === 'C:\\my file%.rs', 'Mixed %20 and literal % decode failed');
    }

    // 5. ConfigurationChangeEvent.affectsConfiguration(section, scope)
    {
      const cfgEvents = [];
      const sub = vscode.workspace.onDidChangeConfiguration((e) => cfgEvents.push(e));
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['editor.tabSize'],
        affectedFolderUris: ['file:///C:/Workspaces/RootA'],
      });
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['editor.tabSize'],
        affectedFolderUris: [],
      });
      assert(cfgEvents.length === 2, 'Expected 2 config events');
      assert(cfgEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.file('C:\\Workspaces\\RootA\\src\\a.rs')) === true, 'Folder A file should be affected');
      assert(cfgEvents[0].affectsConfiguration('editor.tabSize', { uri: vscode.Uri.file('C:\\Workspaces\\RootA') }) === true, 'Folder A workspaceFolder should be affected');
      assert(cfgEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.file('D:\\Projects\\App\\b.rs')) === false, 'Unrelated folder B file must not be affected');
      assert(cfgEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.file('C:\\Workspaces\\RootA2\\x.rs')) === false, 'Sibling prefix RootA2 must not be affected');
      assert(cfgEvents[0].affectsConfiguration('editor.tabSize') === true, 'Unscoped affectsConfiguration should be true');
      assert(cfgEvents[1].affectsConfiguration('editor.tabSize', vscode.Uri.file('D:\\Projects\\App\\b.rs')) === true, 'Global change must affect all scopes');
      sub.dispose();
    }

    // 6. window.activeTextEditor sync null clearing & 0-arg workspace.openTextDocument()
    {
      let syncEditor = { id: 'ed_sync', document: { uri: 'file:///a.rs', languageId: 'rust', text: 'a' } };
      const savedCallMisc = rpc.call;
      const openPayloads = [];
      rpc.call = async (method, params) => {
        if (method === 'window.getActiveTextEditor') return syncEditor;
        if (method === 'workspace.openTextDocument') {
          openPayloads.push(params);
          return { uri: 'untitled:Untitled-1', fileName: 'Untitled-1', languageId: 'plaintext', text: '', isUntitled: true };
        }
        return null;
      };
      rpc.setSyncHandler((method) => (method === 'window.getActiveTextEditor' ? syncEditor : undefined));
      try {
        assert(vscode.window.activeTextEditor && vscode.window.activeTextEditor.id === 'ed_sync', 'Expected ed_sync');
        syncEditor = null;
        assert(vscode.window.activeTextEditor === undefined, 'Expected activeTextEditor to clear to undefined when sync returns null');

        const untitled = await vscode.workspace.openTextDocument();
        assert(openPayloads.length === 1 && !('uri' in openPayloads[0]), '0-arg openTextDocument must omit uri');
        assert(untitled && untitled.isUntitled === true, '0-arg openTextDocument must return untitled proxy');
      } finally {
        rpc.setSyncHandler(null);
        rpc.call = savedCallMisc;
      }
    }
  }

  console.log('[Test] Testing M1.2 Iteration 3 fixes (Uri.toString non-authority, commands.js reverse split, webview.postMessage close safety, affectsConfiguration untitled)...');
  {
    const { PassThrough } = require('stream');

    // 1. Uri.toString() non-authority schemes (untitled:, mailto:) & canonicalDocKey roundtrip
    {
      const untitledUri = vscode.Uri.parse('untitled:Untitled-1');
      assert(untitledUri.toString() === 'untitled:Untitled-1', 'untitled Uri.toString mismatch: ' + untitledUri.toString());
      const reparsedUntitled = vscode.Uri.parse(untitledUri.toString());
      assert(reparsedUntitled.scheme === 'untitled' && reparsedUntitled.authority === '' && reparsedUntitled.path === 'Untitled-1', 'untitled roundtrip mismatch');

      const mailtoUri = vscode.Uri.parse('mailto:user@example.com');
      assert(mailtoUri.toString() === 'mailto:user@example.com', 'mailto Uri.toString mismatch: ' + mailtoUri.toString());
      const mailtoQueryUri = vscode.Uri.parse('mailto:user@example.com?subject=hi#frag');
      assert(mailtoQueryUri.toString() === 'mailto:user@example.com?subject=hi#frag', 'mailto query/fragment mismatch: ' + mailtoQueryUri.toString());

      assert(vscode.Uri.parse('file:///C:/a').toString() === 'file:///C:/a', 'file Uri.toString mismatch');
      assert(vscode.Uri.parse('http://example.com/a').toString() === 'http://example.com/a', 'http Uri.toString mismatch');
    }

    // 2. commands.js reverse split disposal (d2.dispose() must NOT fall back to Module 1 localCommands)
    {
      const savedCallCmd = rpc.call;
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
      try {
        const commandsPath = require.resolve('./vscode-api/commands');
        const lowerCmds = require('./vscode-api/commands');
        const d1 = lowerCmds.registerCommand('iter3.reverseSplit', () => 'stale_lower');
        delete require.cache[commandsPath];
        const upperCmds = require('./vscode-api/commands');
        const d2 = upperCmds.registerCommand('iter3.reverseSplit', () => 'active_upper');
        d2.dispose();

        const listed = await lowerCmds.getCommands(false);
        assert(!listed.includes('iter3.reverseSplit'), 'Deleted command must not be returned via stale localCommands in getCommands');
        let notFoundCode = null;
        try {
          await lowerCmds.executeCommand('iter3.reverseSplit');
        } catch (err) {
          notFoundCode = err && err.code;
        }
        assert(notFoundCode === 'COMMAND_NOT_FOUND', 'executeCommand must route to Rust and reject, not run stale d1');
        assert(execRoutedToRust.includes('iter3.reverseSplit'), 'executeCommand should have routed to Rust');
        d1.dispose();
      } finally {
        rpc.call = savedCallCmd;
      }
    }

    // 3. webview.postMessage() unawaited before stopStdioTransport() resolves false with 0 unhandledRejections
    {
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
        assert(clientIn.isPaused() === false, 'startStdioTransport must resume input stream');
        const panel = vscode.window.createWebviewPanel('iter3.wv', 'Iter3 Webview', vscode.ViewColumn.One);
        const postPromise = panel.webview.postMessage({ ping: 1 });
        rpc.stopStdioTransport();
        assert(pauseCalled === true && clientIn.isPaused() === true, 'stopStdioTransport must pause input stream');
        const postResult = await postPromise;
        await new Promise((r) => setTimeout(r, 20));
        assert(postResult === false, 'webview.postMessage on transport close must resolve false, got ' + postResult);
        assert(unhandled.length === 0, 'Expected 0 unhandledRejections from webview.postMessage, got ' + unhandled.length);
        panel.dispose();

        // Active transport RPC error must still reject
        const savedCallWv = rpc.call;
        rpc.call = async () => {
          const err = new Error('active webview failure');
          err.code = 'INTERNAL_ERROR';
          throw err;
        };
        try {
          const panel2 = vscode.window.createWebviewPanel('iter3.wv2', 'Iter3 Webview 2', vscode.ViewColumn.One);
          let caughtErr = null;
          try {
            await panel2.webview.postMessage({ ping: 2 });
          } catch (e) {
            caughtErr = e;
          }
          assert(caughtErr && caughtErr.code === 'INTERNAL_ERROR', 'Active transport error must still reject');
          panel2.dispose();
        } finally {
          rpc.call = savedCallWv;
        }
      } finally {
        process.off('unhandledRejection', onUnhandled);
        rpc.stopStdioTransport();
      }
    }

    // 4. ConfigurationChangeEvent.affectsConfiguration(section, nonFileUri)
    {
      const cfgEvents = [];
      const sub = vscode.workspace.onDidChangeConfiguration((e) => cfgEvents.push(e));
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['editor.tabSize'],
        affectedFolderUris: ['file:///C:/Workspaces/RootA'],
      });
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['editor.tabSize'],
        affectedFolderUris: [],
      });
      assert(cfgEvents.length === 2, 'Expected 2 config events');
      assert(
        cfgEvents[0].affectsConfiguration('editor.tabSize', vscode.Uri.parse('untitled:Untitled-1')) === false,
        'Folder-scoped config change must NOT affect untitled: URI'
      );
      assert(
        cfgEvents[0].affectsConfiguration('editor.tabSize', 'untitled:Untitled-1') === false,
        'Folder-scoped config change must NOT affect untitled: string'
      );
      assert(
        cfgEvents[0].affectsConfiguration('editor.tabSize', { uri: vscode.Uri.parse('https://example.com/doc') }) === false,
        'Folder-scoped config change must NOT affect https: URI'
      );
      assert(
        cfgEvents[1].affectsConfiguration('editor.tabSize', vscode.Uri.parse('untitled:Untitled-1')) === true,
        'Global config change must affect untitled: URI'
      );
      sub.dispose();
    }
  }

  console.log('[Test] Testing node-compat/buffer.js (encodings, slice/subarray, BE/LE, bounds)...');
  {
    const bufMod = require('./node-compat/buffer');
    const CompatBuffer = bufMod.Buffer || bufMod;
    assert(typeof bufMod.SlowBuffer === 'function', 'SlowBuffer export missing');
    assert(typeof bufMod.kMaxLength === 'number' && bufMod.kMaxLength > 0, 'kMaxLength export missing');
    assert(bufMod.INSPECT_MAX_BYTES === 50, 'INSPECT_MAX_BYTES mismatch');
    assert(bufMod.constants && bufMod.constants.MAX_LENGTH === bufMod.kMaxLength, 'constants mismatch');

    const utf8 = CompatBuffer.from('café 🚀', 'utf8');
    assert(CompatBuffer.isBuffer(utf8) === true, 'CompatBuffer.isBuffer(utf8) failed');
    assert(CompatBuffer.isBuffer(new Uint8Array(4)) === false, 'Uint8Array must not satisfy isBuffer');
    assert(utf8.toString('utf8') === 'café 🚀', 'UTF-8 roundtrip failed');
    assert(String(utf8) === 'café 🚀', 'Buffer.prototype.toString() default utf8 failed');
    assert(CompatBuffer.byteLength('café 🚀', 'utf8') === utf8.length, 'byteLength UTF-8 mismatch');

    assert(CompatBuffer.isEncoding('utf8') && CompatBuffer.isEncoding('UTF-8'), 'isEncoding utf8 failed');
    assert(CompatBuffer.isEncoding('base64url') && CompatBuffer.isEncoding('ucs2'), 'isEncoding base64url/ucs2 failed');
    assert(!CompatBuffer.isEncoding('unknown-enc'), 'isEncoding must reject unknown encoding');

    const hexBuf = CompatBuffer.from('deadbeef', 'hex');
    assert(hexBuf.readUInt32BE(0) === 0xdeadbeef, 'readUInt32BE failed');
    assert(hexBuf.readUInt32LE(0) === 0xefbeadde, 'readUInt32LE failed');
    assert(hexBuf.toString('hex') === 'deadbeef', 'hex toString failed');
    assert(hexBuf.toString('base64') === '3q2+7w==', 'base64 toString failed');
    assert(hexBuf.toString('base64url') === '3q2-7w', 'base64url toString failed');
    assert(CompatBuffer.from('3q2-7w', 'base64url').toString('hex') === 'deadbeef', 'base64url decode failed');
    assert(CompatBuffer.from('hi', 'utf16le').toString('ucs2') === 'hi', 'utf16le/ucs2 roundtrip failed');
    assert(CompatBuffer.from('ABC', 'ascii').toString('latin1') === 'ABC', 'ascii/latin1 roundtrip failed');

    const a = CompatBuffer.alloc(2, 0x41);
    const b = CompatBuffer.from('BC');
    const c = CompatBuffer.concat([a, b]);
    assert(c.toString('utf8') === 'AABC', 'Buffer.concat failed');
    assert(c.indexOf('AB') === 1 && c.includes('BC') === true, 'indexOf/includes failed');

    const sliceView = c.slice(1, 3);
    assert(CompatBuffer.isBuffer(sliceView), 'slice must return Buffer');
    sliceView[0] = 0x5a; // 'Z'
    assert(c.toString('utf8') === 'AZBC', 'Buffer.prototype.slice must share memory');

    const subView = c.subarray(2, 4);
    assert(CompatBuffer.isBuffer(subView) && subView.toString('utf8') === 'BC', 'subarray failed');

    const wBuf = CompatBuffer.alloc(16);
    const written = wBuf.write('hello', 2, 5, 'utf8');
    assert(written === 5 && wBuf.toString('utf8', 2, 7) === 'hello', 'Buffer.write failed');
    wBuf.writeInt16BE(-1234, 8);
    assert(wBuf.readInt16BE(8) === -1234, 'writeInt16BE/readInt16BE failed');
    wBuf.writeInt32LE(-0x123456, 10);
    assert(wBuf.readInt32LE(10) === -0x123456, 'writeInt32LE/readInt32LE failed');

    const copyDest = CompatBuffer.alloc(4);
    assert(CompatBuffer.from('abcdef').copy(copyDest, 0, 1, 5) === 4, 'copy count mismatch');
    assert(copyDest.equals(CompatBuffer.from('bcde')), 'copy/equals failed');
    assert(CompatBuffer.compare(CompatBuffer.from('a'), CompatBuffer.from('b')) < 0, 'Buffer.compare failed');
    assert(CompatBuffer.isBuffer(bufMod.SlowBuffer(4)), 'SlowBuffer must return Buffer');

    let negAllocThrew = false;
    try { CompatBuffer.alloc(-1); } catch (e) { negAllocThrew = e instanceof RangeError; }
    assert(negAllocThrew, 'Buffer.alloc(-1) must throw RangeError');

    let oobReadThrew = false;
    try { CompatBuffer.from([1, 2]).readUInt32BE(0); } catch (e) { oobReadThrew = e instanceof RangeError; }
    assert(oobReadThrew, 'out-of-bounds readUInt32BE must throw RangeError');

    // Tier 5 regression: Buffer.prototype.write bounds & NaN validation
    for (const [args, label] of [
      [['a', NaN], 'write NaN offset'],
      [['a', 0, NaN], 'write NaN length'],
      [['a', Infinity], 'write Infinity offset'],
      [['a', 1.5], 'write fractional offset'],
      [['a', 0, 1.5], 'write fractional length'],
      [['a', -1], 'write negative offset'],
      [['a', 5], 'write >length offset'],
    ]) {
      let threwRange = false;
      try { CompatBuffer.alloc(4).write(...args); } catch (e) { threwRange = e instanceof RangeError; }
      assert(threwRange, label + ' must throw RangeError');
    }
    let nullWriteThrew = false;
    try { CompatBuffer.alloc(4).write('a', null); } catch (e) { nullWriteThrew = e instanceof TypeError; }
    assert(nullWriteThrew, 'write null offset must throw TypeError');

    // Tier 5 regression: WHATWG UTF-8 maximal subpart emits single U+FFFD for truncated multi-byte prefix
    const emojiBytes = CompatBuffer.from('😀');
    assert(emojiBytes.toString('utf8', 0, 2) === '\ufffd', 'truncated 2-byte prefix of 4-byte emoji must emit single U+FFFD');
    assert(emojiBytes.toString('utf8', 0, 3) === '\ufffd', 'truncated 3-byte prefix of 4-byte emoji must emit single U+FFFD');
    assert(CompatBuffer.from([0xf0, 0x80]).toString('utf8') === '\ufffd\ufffd', 'invalid 0xF0 0x80 must emit two U+FFFD');
    assert(CompatBuffer.from([0xf0, 0x9f, 0x41]).toString('utf8') === '\ufffdA', 'truncated 0xF0 0x9F before ASCII must emit one U+FFFD + A');

    // Tier 5 regression: Buffer.prototype.write(str, undefined, ...) ignores trailing args like node:buffer
    const uBuf1 = CompatBuffer.alloc(5);
    assert(uBuf1.write('hello', undefined, 'utf8') === 5 && uBuf1.toString('utf8') === 'hello', 'write(str, undefined, utf8) must return 5');
    const uBuf2 = CompatBuffer.alloc(5);
    assert(uBuf2.write('hello', undefined, 3) === 5 && uBuf2.toString('utf8') === 'hello', 'write(str, undefined, 3) must return 5');
  }

  console.log('[Test] Testing node-compat/url.js (URL, URLSearchParams, parse/format/resolve, fileURLToPath, pathToFileURL, punycode)...');
  {
    const compatUrl = require('./node-compat/url');
    const u = new compatUrl.URL('https://example.com:8443/docs/index.html?q=rust#top');
    assert(u.hostname === 'example.com' && u.port === '8443', 'URL host/port mismatch');
    assert(u.pathname === '/docs/index.html' && u.searchParams.get('q') === 'rust' && u.hash === '#top', 'URL fields mismatch');
    u.searchParams.append('lang', 'js');
    assert(u.search === '?q=rust&lang=js', 'URL searchParams live sync failed');
    assert(compatUrl.URL.canParse('https://example.com') === true, 'URL.canParse valid failed');
    assert(compatUrl.URL.canParse('not a url') === false, 'URL.canParse invalid failed');

    let badUrlThrew = false;
    try { new compatUrl.URL('not a valid url'); } catch (e) { badUrlThrew = e instanceof TypeError; }
    assert(badUrlThrew, 'Malformed URL must throw TypeError');

    const parsed = compatUrl.parse('https://example.com/a?x=1&y=2&x=3', true);
    assert(parsed.query.x[0] === '1' && parsed.query.x[1] === '3' && parsed.query.y === '2', 'url.parse query failed');
    assert(compatUrl.resolve('https://example.com/a/b', '../c') === 'https://example.com/c', 'url.resolve failed');
    assert(compatUrl.format(u) === u.href, 'url.format(URL) failed');

    const winFileUrl = compatUrl.pathToFileURL('C:\\my dir\\100%#?.rs', { windows: true });
    assert(winFileUrl.href === 'file:///C:/my%20dir/100%25%23%3F.rs', 'Windows pathToFileURL encoding failed: ' + winFileUrl.href);
    assert(compatUrl.fileURLToPath(winFileUrl, { windows: true }) === 'C:\\my dir\\100%#?.rs', 'Windows fileURLToPath roundtrip failed');

    const uncUrl = compatUrl.pathToFileURL('\\\\fileserver\\share\\app\\main.rs', { windows: true });
    assert(uncUrl.href === 'file://fileserver/share/app/main.rs', 'UNC pathToFileURL failed: ' + uncUrl.href);
    assert(compatUrl.fileURLToPath(uncUrl, { windows: true }) === '\\\\fileserver\\share\\app\\main.rs', 'UNC fileURLToPath failed');

    const posixUrl = compatUrl.pathToFileURL('/tmp/hello world.txt', { windows: false });
    assert(posixUrl.href === 'file:///tmp/hello%20world.txt', 'POSIX pathToFileURL failed: ' + posixUrl.href);
    assert(compatUrl.fileURLToPath(posixUrl, { windows: false }) === '/tmp/hello world.txt', 'POSIX fileURLToPath failed');

    let nonFileThrew = false;
    try { compatUrl.fileURLToPath('https://example.com/a'); } catch (e) { nonFileThrew = e instanceof TypeError; }
    assert(nonFileThrew, 'fileURLToPath must throw TypeError for non-file URL');

    assert(compatUrl.domainToASCII('münchen.de') === 'xn--mnchen-3ya.de', 'domainToASCII punycode failed');
    assert(compatUrl.domainToUnicode('xn--mnchen-3ya.de') === 'münchen.de', 'domainToUnicode punycode failed');

    // Tier 5 regression: file:///C: without trailing slash matches Node.js URL and fileURLToPath
    const bareDriveUrl = new compatUrl.URL('file:///C:');
    assert(bareDriveUrl.href === 'file:///C:' && bareDriveUrl.pathname === '/C:', 'URL file:///C: href/pathname mismatch: ' + bareDriveUrl.href);
    assert(compatUrl.fileURLToPath('file:///C:', { windows: true }) === 'C:', 'fileURLToPath file:///C: must return C:');
    assert(compatUrl.fileURLToPath('file:///C:/', { windows: true }) === 'C:\\', 'fileURLToPath file:///C:/ must return C:\\\\');
  }

  console.log('[Test] Testing node-compat/util.js (format, inspect, promisify, callbackify, isDeepStrictEqual, TextEncoder/Decoder, types)...');
  {
    const compatUtil = require('./node-compat/util');
    assert(compatUtil.format('%s=%d %%', 'port', 8080) === 'port=8080 %', 'util.format failed');
    assert(/a:\s*1/.test(compatUtil.inspect({ a: 1, b: [2, 3] })), 'util.inspect failed');

    const cyclic = { name: 'root' };
    cyclic.self = cyclic;
    assert(compatUtil.inspect(cyclic).includes('[Circular'), 'util.inspect circular failed');
    const jsonCirc = compatUtil.format('%j', cyclic);
    assert(typeof jsonCirc === 'string' && jsonCirc.includes('[Circular]'), 'util.format %j circular failed');

    const asyncAdd = compatUtil.promisify((x, y, cb) => cb(null, x + y));
    assert((await asyncAdd(20, 22)) === 42, 'util.promisify resolve failed');
    const asyncFail = compatUtil.promisify((cb) => cb(new Error('promisify-boom')));
    let pErr = null;
    try { await asyncFail(); } catch (e) { pErr = e; }
    assert(pErr && pErr.message === 'promisify-boom', 'util.promisify reject failed');

    const cbInc = compatUtil.callbackify(async (x) => x + 1);
    const cbVal = await new Promise((resolve, reject) => {
      cbInc(9, (err, v) => (err ? reject(err) : resolve(v)));
    });
    assert(cbVal === 10, 'util.callbackify failed');

    function Base() {}
    Base.prototype.ping = () => 'pong';
    function Sub() {}
    compatUtil.inherits(Sub, Base);
    assert(new Sub().ping() === 'pong' && Sub.super_ === Base, 'util.inherits failed');

    assert(compatUtil.isDeepStrictEqual({ a: [1, NaN], b: new Map([['k', 2]]) }, { a: [1, NaN], b: new Map([['k', 2]]) }) === true, 'isDeepStrictEqual true failed');
    assert(compatUtil.isDeepStrictEqual(+0, -0) === false, 'isDeepStrictEqual +0/-0 failed');
    assert(compatUtil.isDeepStrictEqual({ a: 1 }, { a: '1' }) === false, 'isDeepStrictEqual mismatch failed');

    assert(compatUtil.types.isUint8Array(new Uint8Array(2)) === true, 'types.isUint8Array failed');
    assert(compatUtil.types.isDate(new Date()) === true, 'types.isDate failed');
    assert(compatUtil.types.isRegExp(/abc/) === true, 'types.isRegExp failed');
    assert(compatUtil.types.isPromise(Promise.resolve()) === true, 'types.isPromise failed');
    assert(compatUtil.types.isMap(new Map()) === true && compatUtil.types.isSet(new Set()) === true, 'types.isMap/isSet failed');
    assert(compatUtil.types.isNativeError(new TypeError('x')) === true, 'types.isNativeError failed');

    const enc = new compatUtil.TextEncoder();
    const dec = new compatUtil.TextDecoder();
    assert(dec.decode(enc.encode('rustcode 🚀')) === 'rustcode 🚀', 'TextEncoder/TextDecoder roundtrip failed');

    // Tier 5 regression: TextDecoder UTF-8 maximal subpart truncation
    assert(dec.decode(Uint8Array.from([0xf0, 0x9f])) === '\ufffd', 'TextDecoder truncated 2-byte prefix must emit single U+FFFD');
    assert(dec.decode(Uint8Array.from([0xf0, 0x9f, 0x98])) === '\ufffd', 'TextDecoder truncated 3-byte prefix must emit single U+FFFD');
    assert(dec.decode(Uint8Array.from([0xe2, 0x82])) === '\ufffd', 'TextDecoder truncated 3-byte char must emit single U+FFFD');
    assert(dec.decode(Uint8Array.from([0xf0, 0x80])) === '\ufffd\ufffd', 'TextDecoder invalid 0xF0 0x80 must emit two U+FFFD');

    // Tier 5 regression: isDeepStrictEqual 1-to-1 circular isomorphism & shared DAGs
    const c1 = {}; c1.self = c1;
    const c2 = {}; c2.self = c2;
    const c3 = {}; c3.self = c3;
    const c4 = { self: {} }; c4.self.self = c4.self;
    assert(compatUtil.isDeepStrictEqual(c1, c2) === true, 'isomorphic circular graphs must be equal');
    assert(compatUtil.isDeepStrictEqual(c3, c4) === false, 'asymmetric circular graph c3 vs c4 must be false');
    assert(compatUtil.isDeepStrictEqual(c4, c3) === false, 'asymmetric circular graph c4 vs c3 must be false');
    const shared = { n: 1 };
    assert(compatUtil.isDeepStrictEqual({ p: shared, q: shared }, { p: { n: 1 }, q: { n: 1 } }) === true, 'shared DAG references must still be equal');

    // Tier 5 regression: isDeepStrictEqual Date(NaN) & RegExp.lastIndex + own properties
    assert(compatUtil.isDeepStrictEqual(new Date(NaN), new Date(NaN)) === false, 'Date(NaN) must not be deepStrictEqual');
    const re1 = /abc/g;
    const re2 = /abc/g;
    re1.lastIndex = 2;
    assert(compatUtil.isDeepStrictEqual(re1, re2) === false, 'RegExp with differing lastIndex must not be deepStrictEqual');
    const d1 = new Date(1000); d1.tag = 1;
    const d2 = new Date(1000); d2.tag = 2;
    assert(compatUtil.isDeepStrictEqual(d1, d2) === false, 'Date with differing own properties must not be deepStrictEqual');
  }

  console.log('[Test] Testing node-compat/os.js (env.getOsInfo RPC + fallback)...');
  {
    const osPath = require.resolve('./node-compat/os');
    const savedSync = rpc.callSync;
    try {
      delete require.cache[osPath];
      rpc.setSyncHandler((method) => {
        if (method === 'env.getOsInfo') {
          return {
            platform: 'linux',
            arch: 'arm64',
            type: 'Linux',
            release: '6.8.0-rustcode',
            homedir: '/home/rustcode',
            tmpdir: '/tmp/rustcode',
            hostname: 'rustcode-box',
            eol: '\n',
            cpus: [{ model: 'Mock ARM', speed: 3000, times: { user: 1, nice: 0, sys: 0, idle: 99, irq: 0 } }],
            totalmem: 16 * 1024 * 1024 * 1024,
            freemem: 8 * 1024 * 1024 * 1024,
            uptime: 1234,
            loadavg: [0.1, 0.2, 0.3],
          };
        }
        return null;
      });
      const compatOs = require('./node-compat/os');
      assert(compatOs.platform() === 'linux' && compatOs.arch() === 'arm64', 'os RPC platform/arch mismatch');
      assert(compatOs.homedir() === '/home/rustcode' && compatOs.tmpdir() === '/tmp/rustcode', 'os RPC dirs mismatch');
      assert(compatOs.hostname() === 'rustcode-box' && compatOs.release() === '6.8.0-rustcode', 'os RPC host/release mismatch');
      assert(compatOs.EOL === '\n' && compatOs.cpus().length === 1 && compatOs.cpus()[0].model === 'Mock ARM', 'os RPC EOL/cpus mismatch');
      assert(compatOs.totalmem() === 16 * 1024 * 1024 * 1024 && compatOs.uptime() === 1234, 'os RPC mem/uptime mismatch');
      assert(compatOs.constants && compatOs.constants.signals && compatOs.constants.errno, 'os.constants missing');

      delete require.cache[osPath];
      rpc.setSyncHandler(null);
      const fallbackOs = require('./node-compat/os');
      assert(typeof fallbackOs.homedir() === 'string' && fallbackOs.homedir().length > 0, 'os fallback homedir empty');
      assert(typeof fallbackOs.tmpdir() === 'string' && fallbackOs.tmpdir().length > 0, 'os fallback tmpdir empty');
      assert(fallbackOs.endianness() === 'LE' || fallbackOs.endianness() === 'BE', 'os fallback endianness invalid');
      assert(Array.isArray(fallbackOs.cpus()) && fallbackOs.cpus().length >= 1, 'os fallback cpus empty');
    } finally {
      rpc.setSyncHandler(null);
      rpc.callSync = savedSync;
      delete require.cache[osPath];
    }
  }

  console.log('[Test] Testing node-compat/crypto.js (NIST hashes, HMAC, random, timingSafeEqual, pbkdf2)...');
  {
    const compatCrypto = require('./node-compat/crypto');
    assert(
      compatCrypto.createHash('sha256').update('abc').digest('hex') ===
      'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
      'SHA-256 NIST vector mismatch'
    );
    assert(
      compatCrypto.createHash('sha224').update('abc').digest('hex') ===
      '23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7',
      'SHA-224 NIST vector mismatch'
    );
    assert(
      compatCrypto.createHash('sha1').update('abc').digest('hex') ===
      'a9993e364706816aba3e25717850c26c9cd0d89d',
      'SHA-1 NIST vector mismatch'
    );
    assert(
      compatCrypto.createHash('md5').update('abc').digest('hex') ===
      '900150983cd24fb0d6963f7d28e17f72',
      'MD5 RFC vector mismatch'
    );
    assert(
      compatCrypto.createHash('sha384').update('abc').digest('hex') ===
      'cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7',
      'SHA-384 NIST vector mismatch'
    );
    assert(
      compatCrypto.createHash('sha512').update('abc').digest('hex') ===
      'ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f',
      'SHA-512 NIST vector mismatch'
    );

    const hStream = compatCrypto.createHash('sha256').update('a').update('b');
    const hClone = hStream.copy();
    assert(hStream.update('c').digest('hex') === 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad', 'streaming hash failed');
    assert(hClone.update('d').digest().length === 32, 'hash.copy / buffer digest failed');

    assert(
      compatCrypto.createHmac('sha256', 'key').update('The quick brown fox jumps over the lazy dog').digest('hex') ===
      'f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8',
      'HMAC-SHA256 vector mismatch'
    );
    assert(
      compatCrypto.pbkdf2Sync('password', 'salt', 1, 20, 'sha1').toString('hex') ===
      '0c60c80f961f0e71f3a9b524af6012062fe037a6',
      'PBKDF2 RFC 6070 vector mismatch'
    );

    assert(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(compatCrypto.randomUUID()), 'randomUUID format invalid');
    assert(compatCrypto.randomBytes(16).length === 16, 'randomBytes length mismatch');
    const rInt = compatCrypto.randomInt(10, 20);
    assert(rInt >= 10 && rInt < 20, 'randomInt bounds mismatch');
    assert(compatCrypto.timingSafeEqual(Uint8Array.from([1, 2]), Uint8Array.from([1, 2])) === true, 'timingSafeEqual equal failed');
    assert(compatCrypto.timingSafeEqual(Uint8Array.from([1, 2]), Uint8Array.from([1, 3])) === false, 'timingSafeEqual unequal failed');
    assert(compatCrypto.getHashes().includes('sha256') && compatCrypto.getHashes().includes('sha512'), 'getHashes missing expected algs');

    let badAlgThrew = false;
    try { compatCrypto.createHash('md2-unsupported'); } catch (e) { badAlgThrew = /not supported/i.test(e.message); }
    assert(badAlgThrew, 'unsupported hash algorithm must throw');

    let badLenThrew = false;
    try { compatCrypto.timingSafeEqual(Uint8Array.from([1]), Uint8Array.from([1, 2])); } catch (e) { badLenThrew = e instanceof RangeError; }
    assert(badLenThrew, 'timingSafeEqual mismatched lengths must throw RangeError');
  }

  console.log('[Test] Testing node-compat/child_process.js (spawn, exec, execFile, spawnSync, execSync, live stdio ENOSYS)...');
  {
    const cp = require('./node-compat/child_process');
    const compatUtil = require('./node-compat/util');
    const { PassThrough } = require('stream');
    const savedCallCp = rpc.call;
    try {
      rpc.call = async (method, params) => {
        if (method === 'process.exec') {
          if (params.command === 'fail-cmd') {
            return { pid: 10, exitCode: 2, signal: null, stdout: '', stderr: 'bad flag' };
          }
          return { pid: 11, exitCode: 0, signal: null, stdout: `exec:${params.command}`, stderr: '' };
        }
        if (method === 'process.spawn') {
          if (params.command === 'missing-bin') {
            return { error: { code: 'ENOENT', message: 'ENOENT: missing-bin' } };
          }
          return { pid: 42, exitCode: 0, signal: null, stdout: 'spawn-out\n', stderr: 'warn\n' };
        }
        return null;
      };
      rpc.setSyncHandler((method, params) => {
        if (method === 'process.spawnSync') {
          return { pid: 55, status: params.command === 'false' ? 1 : 0, signal: null, stdout: 'sync-out', stderr: '' };
        }
        if (method === 'process.exec') {
          return { pid: 56, exitCode: 0, signal: null, stdout: 'exec-sync-ok', stderr: '' };
        }
        return null;
      });

      const syncRes = cp.spawnSync('node', ['-v']);
      assert(syncRes.status === 0 && syncRes.stdout === 'sync-out', 'spawnSync failed');
      const syncFail = cp.spawnSync('false');
      assert(syncFail.status === 1, 'spawnSync non-zero status failed');
      assert(cp.execSync('echo hi', { encoding: 'utf8' }) === 'exec-sync-ok', 'execSync utf8 failed');

      const execAsync = compatUtil.promisify(cp.exec);
      const execPromOut = await execAsync('echo ok');
      assert(execPromOut.stdout === 'exec:echo ok', 'promisify(cp.exec) failed');

      const execErr = await new Promise((resolve) => {
        cp.exec('fail-cmd', (err) => resolve(err));
      });
      assert(execErr instanceof Error && execErr.code === 2, 'exec non-zero exit error.code mismatch');

      const efOut = await new Promise((resolve, reject) => {
        cp.execFile('node', ['-v'], (err, stdout) => (err ? reject(err) : resolve(stdout)));
      });
      assert(efOut === 'spawn-out\n', 'execFile failed');

      const child = cp.spawn('node', ['-e', 'console.log(1)']);
      const outChunks = [];
      const errChunks = [];
      child.stdout.on('data', (d) => outChunks.push(String(d)));
      child.stderr.on('data', (d) => errChunks.push(String(d)));
      const closeCode = await new Promise((resolve) => child.on('close', (code) => resolve(code)));
      assert(closeCode === 0 && child.pid === 42, 'spawn close/pid mismatch');
      assert(outChunks.join('') === 'spawn-out\n' && errChunks.join('') === 'warn\n', 'spawn stdout/stderr mismatch');
      assert(child.kill('SIGTERM') === true && child.killed === true, 'child.kill failed');

      const spawnErr = await new Promise((resolve) => {
        const badChild = cp.spawn('missing-bin');
        badChild.on('error', (err) => resolve(err));
      });
      assert(spawnErr instanceof Error && spawnErr.code === 'ENOENT', 'spawn ENOENT error event failed');

      // Live stdio mode without sync handler must throw ENOSYS for spawnSync / execSync
      rpc.setSyncHandler(null);
      const clientIn = new PassThrough();
      const clientOut = new PassThrough();
      rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
      try {
        let syncErrCode = null;
        try { cp.spawnSync('node', ['-v']); } catch (e) { syncErrCode = e.code; }
        assert(syncErrCode === 'ENOSYS', 'spawnSync in live stdio without sync op must throw ENOSYS');
        let execSyncErrCode = null;
        try { cp.execSync('echo hi'); } catch (e) { execSyncErrCode = e.code; }
        assert(execSyncErrCode === 'ENOSYS', 'execSync in live stdio without sync op must throw ENOSYS');
      } finally {
        rpc.stopStdioTransport();
      }
    } finally {
      rpc.setSyncHandler(null);
      rpc.call = savedCallCp;
    }
  }

  console.log('[Test] Testing Phase 9 M1 vscode.languages advanced providers & types...');
  {
    const md = new vscode.MarkdownString('**Hello** ');
    md.appendCodeblock('let x = 1;', 'rust');
    assert(md.value.includes('**Hello**') && md.value.includes('```rust'), 'MarkdownString failed');

    const legend = new vscode.SemanticTokensLegend(['function', 'variable'], ['declaration', 'readonly']);
    const builder = new vscode.SemanticTokensBuilder(legend);
    builder.push(0, 3, 4, 'function', ['declaration']);
    builder.push(1, 4, 3, 'variable', ['readonly']);
    const semTokens = builder.build('rev-1');
    assert(semTokens.resultId === 'rev-1', 'SemanticTokens resultId mismatch');
    assert(JSON.stringify(semTokens.data) === JSON.stringify([0, 3, 4, 0, 1, 1, 4, 3, 1, 2]), 'SemanticTokensBuilder delta mismatch');

    const loc = new vscode.Location(vscode.Uri.file('/tmp/a.rs'), new vscode.Range(1, 2, 1, 5));
    assert(loc.uri instanceof vscode.Uri && loc.uri.toString() === 'file:///tmp/a.rs' && loc.toJSON().uri === 'file:///tmp/a.rs' && loc.range.start.line === 1, 'Location failed');

    const sigHelp = new vscode.SignatureHelp();
    const sigInfo = new vscode.SignatureInformation('fn foo(a: i32)', new vscode.MarkdownString('Docs'));
    sigInfo.parameters = [new vscode.ParameterInformation('a: i32', 'Param a')];
    sigHelp.signatures.push(sigInfo);
    assert(sigHelp.signatures[0].parameters[0].label === 'a: i32', 'SignatureHelp failed');

    const hint = new vscode.InlayHint(new vscode.Position(0, 5), [new vscode.InlayHintLabelPart(': i32')], vscode.InlayHintKind.Type);
    assert(hint.kind === 1 && hint.label[0].value === ': i32', 'InlayHint failed');

    const lens = new vscode.CodeLens(new vscode.Range(0, 0, 0, 1), { title: 'Run', command: 'test.run' });
    assert(lens.isResolved === true, 'CodeLens isResolved failed');

    const d1 = vscode.languages.registerReferenceProvider('rust', { provideReferences: () => [loc] });
    const d2 = vscode.languages.registerSignatureHelpProvider('rust', { provideSignatureHelp: () => sigHelp }, '(');
    const d3 = vscode.languages.registerImplementationProvider('rust', { provideImplementation: () => [loc] });
    const d4 = vscode.languages.registerTypeDefinitionProvider('rust', { provideTypeDefinition: () => [loc] });
    const d5 = vscode.languages.registerRenameProvider('rust', {
      prepareRename: () => new vscode.Range(0, 0, 0, 3),
      provideRenameEdits: () => {
        const we = new vscode.WorkspaceEdit();
        we.replace(vscode.Uri.file('/tmp/a.rs'), new vscode.Range(0, 0, 0, 3), 'bar');
        return we;
      },
    });
    const d6 = vscode.languages.registerDocumentSemanticTokensProvider('rust', { provideDocumentSemanticTokens: () => semTokens }, legend);
    const d7 = vscode.languages.registerInlayHintsProvider('rust', { provideInlayHints: () => [hint] });
    const d8 = vscode.languages.registerCodeLensProvider('rust', { provideCodeLenses: () => [lens] });
    const d9 = vscode.languages.registerDocumentLinkProvider('rust', { provideDocumentLinks: () => [new vscode.DocumentLink(new vscode.Range(0, 0, 0, 5), 'https://example.com')] });
    const chItem = new vscode.CallHierarchyItem(12, 'foo', 'mod', vscode.Uri.file('/tmp/a.rs'), new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 3, 0, 6));
    const d10 = vscode.languages.registerCallHierarchyProvider('rust', {
      prepareCallHierarchy: () => [chItem],
      provideCallHierarchyIncomingCalls: () => [new vscode.CallHierarchyIncomingCall(chItem, [new vscode.Range(1, 0, 1, 3)])],
      provideCallHierarchyOutgoingCalls: () => [new vscode.CallHierarchyOutgoingCall(chItem, [new vscode.Range(1, 0, 1, 3)])],
    });
    const thItem = new vscode.TypeHierarchyItem(11, 'MyTrait', 'mod', vscode.Uri.file('/tmp/a.rs'), new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 6, 0, 13));
    const d11 = vscode.languages.registerTypeHierarchyProvider('rust', {
      prepareTypeHierarchy: () => [thItem],
      provideTypeHierarchySupertypes: () => [thItem],
      provideTypeHierarchySubtypes: () => [thItem],
    });

    const sigRes = await rpc.handleIncomingRequest('languages.provideSignatureHelp', { providerId: 'rust', uri: 'file:///tmp/a.rs', position: { line: 0, character: 1 } });
    assert(sigRes && sigRes.signatures.length === 1, 'provideSignatureHelp RPC failed');
    const semRes = await rpc.handleIncomingRequest('languages.provideDocumentSemanticTokens', { providerId: 'rust', uri: 'file:///tmp/a.rs' });
    assert(semRes && semRes.legend && semRes.data.length === 10, 'provideDocumentSemanticTokens RPC failed');
    const renameRes = await rpc.handleIncomingRequest('languages.provideRenameEdits', { providerId: 'rust', uri: 'file:///tmp/a.rs', position: { line: 0, character: 1 }, newName: 'bar' });
    assert(renameRes && renameRes.changes && renameRes.changes['file:///tmp/a.rs'].length === 1, 'provideRenameEdits RPC failed');
    const callRes = await rpc.handleIncomingRequest('languages.provideCallHierarchyIncomingCalls', { providerId: 'rust', item: chItem });
    assert(Array.isArray(callRes) && callRes.length === 1, 'provideCallHierarchyIncomingCalls RPC failed');

    [d1, d2, d3, d4, d5, d6, d7, d8, d9, d10, d11].forEach((d) => d.dispose());
  }

  console.log('[Test] Testing Phase 10 M1/M2 APIs (VFS, WebviewView, LogOutputChannel, Tree D&D, SecretStorage, CustomExecution, Node Hook)...');
  {
    assert(vscode.LogLevel.Trace === 1 && vscode.LogLevel.Error === 5, 'LogLevel enum mismatch');
    assert(vscode.FileChangeType.Created === 2 && vscode.FileChangeType.Deleted === 3, 'FileChangeType mismatch');
    assert(vscode.TreeItemCheckboxState.Checked === 1, 'TreeItemCheckboxState mismatch');

    // 1. VFS FileSystemProvider + TextDocumentContentProvider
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
    const readBytes = await rpc.handleIncomingRequest('vfs.readFile', { uri: 'memfs:///hello.txt' });
    assert(Buffer.from(readBytes).toString('utf8') === 'hello vfs', 'vfs.readFile failed');
    await vscode.workspace.fs.writeFile(vscode.Uri.parse('memfs:///new.txt'), Buffer.from('abc'));
    const newRead = await vscode.workspace.fs.readFile(vscode.Uri.parse('memfs:///new.txt'));
    assert(Buffer.from(newRead).toString('utf8') === 'abc', 'workspace.fs custom scheme write/read failed');
    vfsDisp.dispose();

    const docDisp = vscode.workspace.registerTextDocumentContentProvider('git-show', {
      provideTextDocumentContent: (uri) => `content for ${uri.path}`,
    });
    const resolvedDoc = await rpc.handleIncomingRequest('vfs.provideTextDocumentContent', { uri: 'git-show:///lib.rs' });
    assert(resolvedDoc === 'content for /lib.rs', 'TextDocumentContentProvider RPC failed');
    docDisp.dispose();

    // 2. WebviewViewProvider
    const receivedWvMsgs = [];
    const wvDisp = vscode.window.registerWebviewViewProvider('rustcode.explorerAssistant', {
      resolveWebviewView(wv) {
        wv.title = 'Assistant';
        wv.webview.html = '<h1>Ready</h1>';
        wv.webview.onDidReceiveMessage((m) => receivedWvMsgs.push(m));
      },
    });
    const resWv = await rpc.handleIncomingRequest('window.resolveWebviewView', { viewId: 'rustcode.explorerAssistant' });
    assert(resWv.resolved === true && resWv.html === '<h1>Ready</h1>', 'resolveWebviewView failed');
    vscode.window._dispatchWebviewViewMessage({ viewId: 'rustcode.explorerAssistant', message: { ping: 42 } });
    assert(receivedWvMsgs.length === 1 && receivedWvMsgs[0].ping === 42, 'WebviewView inbound message failed');
    wvDisp.dispose();

    // 3. LogOutputChannel + TreeView DragAndDrop
    const logCh = vscode.window.createOutputChannel('Phase10Log', { log: true });
    logCh.setLogLevel(vscode.LogLevel.Warning);
    assert(logCh.logLevel === vscode.LogLevel.Warning, 'LogOutputChannel setLogLevel failed');
    logCh.warn('disk almost full');
    logCh.dispose();

    let droppedPayload = null;
    const tvDnd = vscode.window.createTreeView('phase10.dndTree', {
      dragAndDropController: {
        dragMimeTypes: ['text/plain'],
        dropMimeTypes: ['text/plain'],
        handleDrag(sources, dt) { dt.set('text/plain', sources.join(',')); },
        handleDrop(target, dt) { droppedPayload = dt.get('text/plain').value + '@' + target; },
      },
    });
    const dragData = await rpc.handleIncomingRequest('treeView.handleDrag', {
      viewId: 'phase10.dndTree',
      sourceElementIds: ['a', 'b'],
    });
    assert(dragData['text/plain'] === 'a,b', 'treeView.handleDrag failed');
    await rpc.handleIncomingRequest('treeView.handleDrop', {
      viewId: 'phase10.dndTree',
      targetElementId: 'folder',
      dataTransfer: dragData,
    });
    assert(droppedPayload === 'a,b@folder', 'treeView.handleDrop failed');
    tvDnd.dispose();

    // 4. ping & Module Resolution Diagnostics
    const pong = await rpc.handleIncomingRequest('extHost.ping', {});
    assert(pong.pong === true && pong.memory && typeof pong.memory.rssBytes === 'number', 'extHost.ping failed');
    const diag = rpc.getModuleResolutionDiagnostics();
    assert(diag.hookInstalled === true && diag.mode === 'native-node' && diag.nativeBuiltinsAvailable === true, 'module resolution diagnostics failed');

    // 5. Workspace Trust: workspace.isTrusted + workspace.onDidGrantWorkspaceTrust + webview.asWebviewUri
    let grantEvents = 0;
    const trustDisp = vscode.workspace.onDidGrantWorkspaceTrust(() => {
      grantEvents += 1;
    });
    rpc.dispatchNotification('workspace.onDidChangeTrust', { isTrusted: false });
    assert(vscode.workspace.isTrusted === false, 'workspace.isTrusted should become false on Restricted Mode');
    rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
    assert(vscode.workspace.isTrusted === true, 'workspace.isTrusted should become true on trust grant');
    assert(grantEvents === 1, 'onDidGrantWorkspaceTrust should fire once on grant');
    // Repeated grant notification must not double-fire
    rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
    assert(grantEvents === 1, 'onDidGrantWorkspaceTrust should not double-fire');
    trustDisp.dispose();

    const samplePanel = vscode.window.createWebviewPanel('phase12.sec', 'SecPanel', 1, {
      enableScripts: false,
      localResourceRoots: [vscode.Uri.file('/tmp/assets')],
    });
    const mappedUri = samplePanel.webview.asWebviewUri(vscode.Uri.file('/tmp/assets/app.js'));
    assert(mappedUri.scheme === 'rustcode-webview' && mappedUri.path.endsWith('/assets/app.js'), 'asWebviewUri should map file URI to rustcode-webview');
    samplePanel.dispose();
  }

  console.log('[Test] Testing Phase 2 M2.1 ESM activation, deactivate(), and vscode.l10n...');
  {
    const fs = require('fs');
    const os = require('os');
    const nodePath = require('path');

    assert(vscode.version === '1.100.0', 'vscode.version must be 1.100.0');
    rpc.installVscodeModuleHook();
    const hookDiag = rpc.getModuleResolutionDiagnostics();
    assert(hookDiag.hookInstalled === true && hookDiag.esmHookInstalled === true, 'Both CJS and ESM vscode hooks must be installed');

    const tmpRoot = fs.mkdtempSync(nodePath.join(os.tmpdir(), 'rustcode-m2-esm-'));
    try {
      // 1. ESM extension via "type": "module" in package.json
      const esmPkgDir = nodePath.join(tmpRoot, 'esm-pkg');
      fs.mkdirSync(esmPkgDir, { recursive: true });
      fs.writeFileSync(
        nodePath.join(esmPkgDir, 'package.json'),
        JSON.stringify({ name: 'esm-pkg', version: '1.0.0', type: 'module', main: './index.js' })
      );
      fs.writeFileSync(
        nodePath.join(esmPkgDir, 'index.js'),
        [
          "import * as vscode from 'vscode';",
          "import { Uri, commands, comments } from 'vscode';",
          "let deactivatedFlag = false;",
          "let disposedOrder = [];",
          "export async function activate(context) {",
          "  context.subscriptions.push({ dispose() { disposedOrder.push('first'); } });",
          "  context.subscriptions.push({ dispose() { disposedOrder.push('second'); } });",
          "  context.subscriptions.push(commands.registerCommand('esmPkg.ping', (x) => `pong:${x}:${vscode.version}`));",
          "  return {",
          "    sameUriCtor: Uri === vscode.Uri,",
          "    hasComments: typeof comments.createCommentController === 'function',",
          "    storageUriIsUri: context.storageUri instanceof Uri,",
          "    globalStorageUriIsUri: context.globalStorageUri instanceof Uri,",
          "    logUriIsUri: context.logUri instanceof Uri,",
          "    extensionUriIsUri: context.extensionUri instanceof Uri,",
          "    storagePath: context.storageUri.fsPath,",
          "    globalStoragePath: context.globalStorageUri.fsPath,",
          "    logPath: context.logUri.fsPath,",
          "    isDeactivated: () => deactivatedFlag,",
          "    getDisposedOrder: () => disposedOrder.slice(),",
          "  };",
          "}",
          "export async function deactivate() {",
          "  await new Promise((r) => setTimeout(r, 10));",
          "  deactivatedFlag = true;",
          "}",
        ].join('\n')
      );

      // 2. ESM extension via .mjs entry point
      const mjsDir = nodePath.join(tmpRoot, 'mjs-ext');
      fs.mkdirSync(mjsDir, { recursive: true });
      fs.writeFileSync(
        nodePath.join(mjsDir, 'ext.mjs'),
        [
          "import vscode, { Position } from 'vscode';",
          "export function activate() {",
          "  return { mjsOk: true, pos: new Position(2, 3), ver: vscode.version };",
          "}",
          "export function deactivate() {",
          "  return new Promise(() => {});", // intentionally hangs to test timeout guard
          "}",
        ].join('\n')
      );

      const actRes1 = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.esm-pkg',
        extensionPath: esmPkgDir,
        packageJSON: { name: 'esm-pkg', type: 'module', main: './index.js' },
      });
      assert(actRes1 && actRes1.activated === true, 'ESM package activation failed');
      const esmExt = vscode.extensions.getExtension('test.esm-pkg');
      assert(esmExt && esmExt.isActive === true, 'ESM extension should be active');
      assert(esmExt.exports.sameUriCtor === true && esmExt.exports.hasComments === true, 'ESM vscode named imports failed');
      assert(
        esmExt.exports.storageUriIsUri &&
        esmExt.exports.globalStorageUriIsUri &&
        esmExt.exports.logUriIsUri &&
        esmExt.exports.extensionUriIsUri,
        'Context storage/log/extension URIs must be real Uri instances'
      );
      assert(
        !esmExt.exports.storagePath.startsWith(esmPkgDir) &&
        !esmExt.exports.globalStoragePath.startsWith(esmPkgDir) &&
        !esmExt.exports.logPath.startsWith(esmPkgDir),
        'Isolated storage/log directories must NOT live inside extPath'
      );
      const pingOut = await vscode.commands.executeCommand('esmPkg.ping', 'ok');
      assert(pingOut === 'pong:ok:1.100.0', 'ESM-registered command failed: ' + pingOut);

      // Deactivate ESM extension and verify async deactivate() + reverse subscription disposal
      const deactRes1 = await rpc.handleIncomingRequest('extensions.deactivate', {
        id: 'test.esm-pkg',
        reason: 'disable',
        timeoutMs: 1000,
      });
      assert(deactRes1.deactivated === true && deactRes1.hadDeactivate === true && deactRes1.timedOut === false, 'ESM deactivate failed');
      assert(esmExt.isActive === false, 'ESM extension isActive should be false after deactivate');
      assert(rpc.hasCommandHandler('esmPkg.ping') === false, 'ESM command subscription should be disposed');

      // Activate .mjs extension and test deactivate timeout + extHost.shutdown
      const actRes2 = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.mjs-ext',
        extensionPath: mjsDir,
        packageJSON: { name: 'mjs-ext', main: './ext.mjs' },
      });
      assert(actRes2 && actRes2.activated === true, '.mjs extension activation failed');
      const mjsExt = vscode.extensions.getExtension('test.mjs-ext');
      assert(mjsExt && mjsExt.exports && mjsExt.exports.mjsOk === true && mjsExt.exports.pos.line === 2, '.mjs exports mismatch');

      const shutdownRes = await rpc.handleIncomingRequest('extHost.shutdown', { timeoutMs: 60 });
      assert(shutdownRes.count >= 1, 'extHost.shutdown should deactivate active extensions');
      const mjsDeact = shutdownRes.deactivated.find((d) => d.id === 'test.mjs-ext');
      assert(mjsDeact && mjsDeact.timedOut === true, 'Hung deactivate() must time out cleanly');

      // 2b. Extensionless ESM main ("./out/extension" -> out/extension.js), directory main ("./out" -> out/index.js), and extensionless .mjs main ("./out/mod" -> out/mod.mjs)
      const extlessEsmDir = nodePath.join(tmpRoot, 'extless-esm');
      fs.mkdirSync(nodePath.join(extlessEsmDir, 'out'), { recursive: true });
      fs.writeFileSync(
        nodePath.join(extlessEsmDir, 'package.json'),
        JSON.stringify({ name: 'extless-esm', version: '1.0.0', type: 'module', main: './out/extension' })
      );
      fs.writeFileSync(
        nodePath.join(extlessEsmDir, 'out', 'extension.js'),
        "import { version } from 'vscode'; export function activate() { return { kind: 'extless-esm', version }; }\n"
      );
      const extlessRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.extless-esm',
        extensionPath: extlessEsmDir,
        packageJSON: { name: 'extless-esm', type: 'module', main: './out/extension' },
      });
      assert(extlessRes && extlessRes.activated === true, 'Extensionless ESM main activation failed');
      assert(vscode.extensions.getExtension('test.extless-esm').exports.kind === 'extless-esm', 'Extensionless ESM exports mismatch');

      const dirMainEsmDir = nodePath.join(tmpRoot, 'dirmain-esm');
      fs.mkdirSync(nodePath.join(dirMainEsmDir, 'out'), { recursive: true });
      fs.writeFileSync(
        nodePath.join(dirMainEsmDir, 'package.json'),
        JSON.stringify({ name: 'dirmain-esm', version: '1.0.0', type: 'module', main: './out' })
      );
      fs.writeFileSync(
        nodePath.join(dirMainEsmDir, 'out', 'index.js'),
        "import { Uri } from 'vscode'; export function activate() { return { kind: 'dirmain-esm', isUri: Uri.file('/a') instanceof Uri }; }\n"
      );
      const dirMainRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.dirmain-esm',
        extensionPath: dirMainEsmDir,
        packageJSON: { name: 'dirmain-esm', type: 'module', main: './out' },
      });
      assert(dirMainRes && dirMainRes.activated === true, 'Directory ESM main activation failed');
      assert(vscode.extensions.getExtension('test.dirmain-esm').exports.isUri === true, 'Directory ESM exports mismatch');

      const extlessMjsDir = nodePath.join(tmpRoot, 'extless-mjs');
      fs.mkdirSync(nodePath.join(extlessMjsDir, 'out'), { recursive: true });
      fs.writeFileSync(
        nodePath.join(extlessMjsDir, 'out', 'mod.mjs'),
        "import { Position } from 'vscode'; export function activate() { return { kind: 'extless-mjs', line: new Position(4, 1).line }; }\n"
      );
      const extlessMjsRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.extless-mjs',
        extensionPath: extlessMjsDir,
        packageJSON: { name: 'extless-mjs', main: './out/mod' },
      });
      assert(extlessMjsRes && extlessMjsRes.activated === true, 'Extensionless .mjs main activation failed');
      assert(vscode.extensions.getExtension('test.extless-mjs').exports.line === 4, 'Extensionless .mjs exports mismatch');

      // 2c. Late rejection after deactivate() timeout must NOT cause unhandledRejection
      const lateRejectDir = nodePath.join(tmpRoot, 'late-reject-ext');
      fs.mkdirSync(lateRejectDir, { recursive: true });
      fs.writeFileSync(
        nodePath.join(lateRejectDir, 'index.js'),
        [
          'exports.activate = function () { return { ok: true }; };',
          'exports.deactivate = function () {',
          '  return new Promise((_, reject) => setTimeout(() => reject(new Error("late deactivate boom")), 60));',
          '};',
        ].join('\n')
      );
      const lateAct = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.late-reject-ext',
        extensionPath: lateRejectDir,
        packageJSON: { name: 'late-reject-ext', main: './index.js' },
      });
      assert(lateAct && lateAct.activated === true, 'late-reject-ext activation failed');
      const unhandledErrors = [];
      const onUnhandled = (reason) => { unhandledErrors.push(reason); };
      process.on('unhandledRejection', onUnhandled);
      try {
        const lateDeact = await rpc.handleIncomingRequest('extensions.deactivate', {
          id: 'test.late-reject-ext',
          reason: 'disable',
          timeoutMs: 20,
        });
        assert(lateDeact && lateDeact.deactivated === true && lateDeact.timedOut === true, 'late-reject deactivate should time out');
        await new Promise((r) => setTimeout(r, 100));
        assert(unhandledErrors.length === 0, 'Late rejection after deactivate timeout leaked unhandledRejection: ' + unhandledErrors.map(String).join(', '));
      } finally {
        process.removeListener('unhandledRejection', onUnhandled);
      }

      await rpc.handleIncomingRequest('extHost.shutdown', { timeoutMs: 200 });

      // 3. vscode.l10n bundle loading, Uri instance, positional/named/comment t()
      const bundlePath = nodePath.join(tmpRoot, 'bundle.l10n.fr.json');
      fs.writeFileSync(
        bundlePath,
        JSON.stringify({
          'Hello {0}!': 'Bonjour {0} !',
          'Open {file} ({count})': 'Ouvrir {file} ({count})',
          'Save/verb': 'Enregistrer',
          'Save/noun': 'Sauvegarde',
        })
      );
      const savedL10nEnv = process.env.RUSTCODE_L10N_BUNDLE;
      try {
        process.env.RUSTCODE_L10N_BUNDLE = bundlePath;
        vscode.l10n._reloadFromEnv();
        assert(vscode.l10n.uri instanceof vscode.Uri, 'l10n.uri must be a real Uri instance');
        assert(vscode.l10n.bundle && vscode.l10n.bundle['Hello {0}!'] === 'Bonjour {0} !', 'l10n.bundle did not load');
        assert(vscode.l10n.t('Hello {0}!', 'RustCode') === 'Bonjour RustCode !', 'l10n.t positional failed');
        assert(vscode.l10n.t('Open {file} ({count})', { file: 'a.rs', count: 3 }) === 'Ouvrir a.rs (3)', 'l10n.t named failed');
        assert(vscode.l10n.t({ message: 'Save', comment: 'verb' }) === 'Enregistrer', 'l10n.t comment string failed');
        assert(vscode.l10n.t({ message: 'Save', comment: ['noun'] }) === 'Sauvegarde', 'l10n.t comment array failed');
        assert(vscode.l10n.t('Fallback {0}', 42) === 'Fallback 42', 'l10n.t fallback failed');
      } finally {
        if (savedL10nEnv === undefined) {
          delete process.env.RUSTCODE_L10N_BUNDLE;
        } else {
          process.env.RUSTCODE_L10N_BUNDLE = savedL10nEnv;
        }
        vscode.l10n._setBundle(undefined, undefined);
      }
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  }

  console.log('[Test] Testing Phase 2 M2.2 Core RPC Contracts (TextDocumentProxy, CancellationToken, Uri, Memento, EnvVarCollection)...');
  {
    const savedCallM22 = rpc.call;
    const capturedRpcs = [];
    try {
      rpc.call = async (method, params) => {
        capturedRpcs.push({ method, params });
        if (method === 'commands.executeCommand') {
          return { forwardedCommand: params.command, forwardedArgs: params.args };
        }
        if (method === 'storage.getState') {
          return params.scope === 'global' ? { hydratedKey: 'from-sqlite' } : { wsKey: 7 };
        }
        if (method === 'storage.updateState') {
          return { saved: true };
        }
        return null;
      };

      // Open a multi-line document into cache
      rpc.dispatchNotification('workspace.onDidOpenTextDocument', {
        uri: 'file:///proj/demo.ts',
        fileName: '/proj/demo.ts',
        languageId: 'typescript',
        version: 4,
        isDirty: true,
        isUntitled: false,
        text: 'const greeting = "hello_world";\nfunction computeValue(x: number) {\n  return x + 1;\n}',
      });

      // Verify language providers receive real TextDocumentProxy + real Position + real CancellationToken
      let receivedDoc = null;
      let receivedPos = null;
      let receivedToken = null;
      let cancelFired = false;

      const hoverDisp = vscode.languages.registerHoverProvider('typescript', {
        async provideHover(doc, pos, token) {
          receivedDoc = doc;
          receivedPos = pos;
          receivedToken = token;
          token.onCancellationRequested(() => {
            cancelFired = true;
          });
          await new Promise((r) => setTimeout(r, 30));
          return new vscode.Hover(new vscode.MarkdownString(`word=${doc.getText(doc.getWordRangeAtPosition(pos))}`));
        },
      });

      const hoverPromise = rpc.handleIncomingRequest('languages.provideHover', {
        providerId: 'typescript',
        uri: 'file:///proj/demo.ts',
        position: { line: 1, character: 12 },
        cancellationId: 'cancel_req_42',
      });
      // Cancel in flight via cancellation RPC notification!
      rpc.dispatchNotification('rpc.cancelRequest', { cancellationId: 'cancel_req_42' });
      const hoverRes = await hoverPromise;
      assert(receivedDoc && receivedDoc.uri instanceof vscode.Uri, 'Provider must receive real TextDocumentProxy with Uri');
      assert(receivedDoc.languageId === 'typescript' && receivedDoc.version === 4 && receivedDoc.lineCount === 4, 'TextDocumentProxy metadata mismatch');
      assert(receivedDoc.lineAt(1).text.includes('computeValue'), 'TextDocumentProxy.lineAt failed');
      assert(receivedDoc.getText(receivedDoc.getWordRangeAtPosition(receivedPos)) === 'computeValue', 'TextDocumentProxy.getWordRangeAtPosition failed');
      assert(receivedPos instanceof vscode.Position && receivedPos.line === 1 && receivedPos.character === 12, 'Provider must receive real Position');
      assert(receivedToken && receivedToken.isCancellationRequested === true && cancelFired === true, 'Provider CancellationToken RPC cancellation failed');
      assert(hoverRes && hoverRes.contents[0].value === 'word=computeValue', 'Hover result mismatch');
      hoverDisp.dispose();

      // Verify Uri objects on DocumentLink, CallHierarchyItem, TypeHierarchyItem
      const dl = new vscode.DocumentLink(new vscode.Range(0, 0, 0, 5), 'https://rustcode.dev/docs');
      assert(dl.target instanceof vscode.Uri && dl.toJSON().target === 'https://rustcode.dev/docs', 'DocumentLink.target must be Uri');
      const chi = new vscode.CallHierarchyItem(vscode.SymbolKind.Function, 'fnA', 'mod', 'file:///proj/demo.ts', new vscode.Range(0, 0, 1, 0), new vscode.Range(0, 0, 0, 3));
      assert(chi.uri instanceof vscode.Uri && chi.toJSON().uri === 'file:///proj/demo.ts', 'CallHierarchyItem.uri must be Uri');
      const thi = new vscode.TypeHierarchyItem(vscode.SymbolKind.Interface, 'IFoo', 'mod', 'file:///proj/demo.ts', new vscode.Range(0, 0, 1, 0), new vscode.Range(0, 0, 0, 4));
      assert(thi.uri instanceof vscode.Uri && thi.toJSON().uri === 'file:///proj/demo.ts', 'TypeHierarchyItem.uri must be Uri');

      // Verify commands.executeCommand forwards ALL args & awaits real result
      const hostCmdRes = await vscode.commands.executeCommand('rust.host.cmd', 'arg1', 2, { nested: true });
      assert(
        hostCmdRes &&
        hostCmdRes.forwardedCommand === 'rust.host.cmd' &&
        hostCmdRes.forwardedArgs.length === 3 &&
        hostCmdRes.forwardedArgs[2].nested === true,
        'commands.executeCommand argument forwarding failed'
      );

      // Verify Memento (globalState/workspaceState) & EnvironmentVariableCollection
      const envMod = require('./vscode-api/env');
      const ctx = envMod._createExtensionContext(
        { id: 'pub.my-ext', extensionPath: '/ext/my-ext', extensionUri: vscode.Uri.file('/ext/my-ext') },
        {
          globalState: { initG: 'hello' },
          workspaceState: { initW: 99 },
          globalStoragePath: '/userdata/globalStorage/pub.my-ext',
          storagePath: '/userdata/workspaceStorage/ws1/pub.my-ext',
          logPath: '/userdata/logs/pub.my-ext',
        }
      );
      assert(ctx.globalState.get('initG') === 'hello' && ctx.workspaceState.get('initW') === 99, 'Memento initial hydration failed');
      assert(ctx.globalState.get('missing', 'def') === 'def', 'Memento defaultValue failed');
      await ctx.globalState.update('theme', 'monokai');
      assert(ctx.globalState.get('theme') === 'monokai' && ctx.globalState.keys().includes('theme'), 'Memento update failed');
      assert(capturedRpcs.some((r) => r.method === 'storage.updateState' && r.params.scope === 'global' && r.params.key === 'theme' && r.params.value === 'monokai'), 'Memento write-through RPC missing');
      await ctx.globalState.update('theme', undefined);
      assert(!ctx.globalState.keys().includes('theme'), 'Memento delete failed');
      assert(capturedRpcs.some((r) => r.method === 'storage.updateState' && r.params.delete === true), 'Memento delete RPC missing');
      ctx.globalState.setKeysForSync(['initG']);
      assert(capturedRpcs.some((r) => r.method === 'storage.setKeysForSync' && r.params.keys[0] === 'initG'), 'Memento setKeysForSync RPC missing');

      assert(ctx.globalStorageUri instanceof vscode.Uri && ctx.globalStorageUri.fsPath.endsWith('pub.my-ext'), 'globalStorageUri mismatch');
      assert(ctx.storageUri instanceof vscode.Uri && ctx.logUri instanceof vscode.Uri, 'storageUri/logUri must be Uri');

      ctx.environmentVariableCollection.persistent = false;
      ctx.environmentVariableCollection.description = 'My Toolchain';
      ctx.environmentVariableCollection.replace('FOO', '1');
      ctx.environmentVariableCollection.append('PATH', ':/opt/bin');
      ctx.environmentVariableCollection.prepend('PATH', '/pre/bin:');
      assert(ctx.environmentVariableCollection.get('FOO').value === '1', 'envVarCollection.get failed');
      const scopedEnv = ctx.environmentVariableCollection.getScoped({ workspaceFolder: { uri: vscode.Uri.file('/ws/a') } });
      scopedEnv.replace('WS_VAR', 'yes');
      assert(scopedEnv.get('WS_VAR').value === 'yes', 'envVarCollection.getScoped failed');
      assert(capturedRpcs.some((r) => r.method === 'env.updateEnvironmentVariables' && r.params.scope === 'file:///ws/a'), 'envVarCollection scoped RPC sync missing');
      ctx.environmentVariableCollection.delete('FOO');
      assert(ctx.environmentVariableCollection.get('FOO') === undefined, 'envVarCollection.delete failed');
      ctx.environmentVariableCollection.clear();
      assert(Array.from(ctx.environmentVariableCollection).length === 0, 'envVarCollection.clear failed');
    } finally {
      rpc.call = savedCallM22;
    }
  }

  console.log('[Test] Testing Phase 2 M2.3 Core Types, Window, Workspace, Languages, Comments, & Namespaces...');
  {
    // 1. Uri.joinPath, Uri.with, Uri.isUri & WorkspaceEdit file ops
    const baseU = vscode.Uri.file('/workspace/project');
    assert(vscode.Uri.isUri(baseU) === true && vscode.Uri.isUri({ scheme: 'file' }) === false, 'Uri.isUri failed');
    const joinedU = vscode.Uri.joinPath(baseU, 'src', '../lib', 'index.ts');
    assert(joinedU.path === '/workspace/project/lib/index.ts', 'Uri.joinPath failed: ' + joinedU.path);
    const winU = vscode.Uri.joinPath(vscode.Uri.file('C:\\work\\app'), '..', '..', 'top.txt');
    assert(winU.path === '/C:/top.txt', 'Uri.joinPath Windows drive guard failed: ' + winU.path);
    const modU = joinedU.with({ scheme: 'git', query: 'ref=HEAD', fragment: 'L10' });
    assert(modU.scheme === 'git' && modU.query === 'ref=HEAD' && modU.fragment === 'L10', 'Uri.with failed');

    const fileEdit = new vscode.WorkspaceEdit();
    fileEdit.createFile(vscode.Uri.file('/workspace/new.txt'), { overwrite: true });
    fileEdit.renameFile(vscode.Uri.file('/workspace/old.txt'), vscode.Uri.file('/workspace/renamed.txt'));
    fileEdit.deleteFile(vscode.Uri.file('/workspace/dead.txt'), { recursive: true });
    const fileEditJson = fileEdit.toJSON();
    assert(fileEdit.size === 3 && fileEditJson.fileOperations.length === 3 && fileEditJson.fileOperations[1].kind === 'rename', 'WorkspaceEdit file ops failed');

    // Verify new types exist and construct properly
    const docSym = new vscode.DocumentSymbol('myFn', 'fn()', vscode.SymbolKind.Function, new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 3, 0, 7));
    const symInfo = new vscode.SymbolInformation('myFn', vscode.SymbolKind.Function, 'mod', new vscode.Location(baseU, new vscode.Range(0, 0, 0, 4)));
    assert(docSym.name === 'myFn' && symInfo.toJSON().location.uri === 'file:///workspace/project', 'DocumentSymbol/SymbolInformation failed');
    const compList = new vscode.CompletionList([new vscode.CompletionItem('foo', vscode.CompletionItemKind.Function)], true);
    assert(compList.isIncomplete === true && compList.items.length === 1, 'CompletionList failed');
    const diagRel = new vscode.DiagnosticRelatedInformation(new vscode.Location(baseU, new vscode.Range(0, 0, 0, 1)), 'declared here');
    assert(vscode.DiagnosticTag.Unnecessary === 1 && diagRel.toJSON().message === 'declared here', 'DiagnosticTag/RelatedInformation failed');
    assert(vscode.ProgressLocation.Notification === 15 && vscode.QuickPickItemKind.Separator === -1 && vscode.QuickInputButtons.Back.tooltip === 'Back', 'Progress/QuickPick enums failed');
    assert(vscode.ColorThemeKind.Dark === 2 && vscode.ExtensionMode.Production === 1 && vscode.ExtensionKind.Workspace === 2, 'Theme/Extension enums failed');
    assert(new vscode.FileDecoration('M', 'Modified', new vscode.ThemeColor('gitDecoration.modifiedResourceForeground')).badge === 'M', 'FileDecoration failed');
    assert(new vscode.FoldingRange(0, 5, vscode.FoldingRangeKind.Region).kind === 3, 'FoldingRange failed');
    assert(new vscode.DocumentHighlight(new vscode.Range(0, 0, 0, 3), vscode.DocumentHighlightKind.Write).kind === 2, 'DocumentHighlight failed');
    assert(new vscode.Color(1, 0.5, 0, 1).green === 0.5 && new vscode.ColorPresentation('#ff8000').label === '#ff8000', 'Color types failed');

    // 2. vscode.languages.match, DiagnosticCollection full API, & new providers
    const tsDoc = { uri: vscode.Uri.file('/repo/src/app.ts'), fileName: '/repo/src/app.ts', languageId: 'typescript' };
    assert(vscode.languages.match('typescript', tsDoc) === 10, 'languages.match exact language failed');
    assert(vscode.languages.match('*', tsDoc) === 5, 'languages.match wildcard failed');
    assert(vscode.languages.match('rust', tsDoc) === 0, 'languages.match mismatch failed');
    assert(vscode.languages.match({ scheme: 'file', pattern: '**/*.ts' }, tsDoc) === 10, 'languages.match scheme+glob failed');
    assert(vscode.languages.match({ pattern: new vscode.RelativePattern('/repo', 'src/*.ts') }, tsDoc) === 5, 'languages.match RelativePattern failed');
    assert(vscode.languages.match({ scheme: 'untitled', language: 'typescript' }, tsDoc) === 0, 'languages.match scheme mismatch failed');
    assert(vscode.languages.match(['rust', { language: 'typescript', scheme: 'file' }], tsDoc) === 10, 'languages.match array failed');
    assert(vscode.languages.match({ notebookType: 'jupyter-notebook' }, { uri: vscode.Uri.parse('vscode-notebook-cell:///a.ipynb'), languageId: 'python', notebookType: 'jupyter-notebook' }) === 10, 'languages.match notebookType failed');
    assert(vscode.languages.match({ pattern: '[z-a]' }, tsDoc) === 0, 'languages.match malformed glob must return 0 without throwing');
    assert(vscode.languages.match({ pattern: new vscode.RelativePattern('/repo', '[z-a]') }, tsDoc) === 0, 'languages.match malformed RelativePattern must return 0 without throwing');

    const diagEvents = [];
    const diagEvDisp = vscode.languages.onDidChangeDiagnostics((e) => diagEvents.push(e.uris.map((u) => u.toString())));
    const dCol = vscode.languages.createDiagnosticCollection('eslint');
    const dUri1 = vscode.Uri.file('/repo/src/a.ts');
    const dUri2 = vscode.Uri.file('/repo/src/b.ts');
    dCol.set([
      [dUri1, [new vscode.Diagnostic(new vscode.Range(0, 0, 0, 5), 'err1', vscode.DiagnosticSeverity.Error)]],
      [dUri2, [new vscode.Diagnostic(new vscode.Range(1, 0, 1, 3), 'warn1', vscode.DiagnosticSeverity.Warning)]],
    ]);
    assert(dCol.has(dUri1) && dCol.get(dUri1).length === 1, 'DiagnosticCollection tuple set/has/get failed');
    const iterated = [];
    dCol.forEach((u, ds) => iterated.push([u.toString(), ds.length]));
    assert(iterated.length === 2 && Array.from(dCol).length === 2, 'DiagnosticCollection forEach/iterator failed');
    assert(vscode.languages.getDiagnostics(dUri1).length === 1 && vscode.languages.getDiagnostics().length >= 2, 'languages.getDiagnostics failed');
    assert(diagEvents.length >= 1, 'onDidChangeDiagnostics should fire on collection set');
    dCol.delete(dUri1);
    assert(!dCol.has(dUri1), 'DiagnosticCollection.delete failed');
    dCol.dispose();
    diagEvDisp.dispose();

    // Register & invoke new M2.3 language providers
    const pDisps = [
      vscode.languages.registerDocumentSymbolProvider('typescript', { provideDocumentSymbols: (doc, tok) => doc.uri instanceof vscode.Uri && tok ? [docSym] : [] }),
      vscode.languages.registerWorkspaceSymbolProvider({ provideWorkspaceSymbols: (q) => [new vscode.SymbolInformation(q, vscode.SymbolKind.Class, '', new vscode.Location(baseU, new vscode.Range(0, 0, 0, 1)))] }),
      vscode.languages.registerDocumentHighlightProvider('typescript', { provideDocumentHighlights: () => [new vscode.DocumentHighlight(new vscode.Range(0, 0, 0, 3))] }),
      vscode.languages.registerDocumentRangeFormattingEditProvider('typescript', { provideDocumentRangeFormattingEdits: (_d, r) => [vscode.TextEdit.replace(r, 'fmt')] }),
      vscode.languages.registerOnTypeFormattingEditProvider('typescript', { provideOnTypeFormattingEdits: (_d, p, ch) => [vscode.TextEdit.insert(p, ch)] }, ';'),
      vscode.languages.registerFoldingRangeProvider('typescript', { provideFoldingRanges: () => [new vscode.FoldingRange(0, 3)] }),
      vscode.languages.registerSelectionRangeProvider('typescript', { provideSelectionRanges: (_d, ps) => ps.map((p) => new vscode.SelectionRange(new vscode.Range(p, p))) }),
      vscode.languages.registerLinkedEditingRangeProvider('typescript', { provideLinkedEditingRanges: () => new vscode.LinkedEditingRanges([new vscode.Range(0, 0, 0, 3)]) }),
      vscode.languages.registerColorProvider('typescript', {
        provideDocumentColors: () => [new vscode.ColorInformation(new vscode.Range(0, 0, 0, 7), new vscode.Color(1, 0, 0, 1))],
        provideColorPresentations: () => [new vscode.ColorPresentation('#ff0000')],
      }),
      vscode.languages.registerEvaluatableExpressionProvider('typescript', { provideEvaluatableExpression: () => new vscode.EvaluatableExpression(new vscode.Range(0, 0, 0, 3), 'foo') }),
      vscode.languages.registerInlineValuesProvider('typescript', { provideInlineValues: () => [new vscode.InlineValueText(new vscode.Range(0, 0, 0, 3), 'x = 1')] }),
      vscode.languages.registerDocumentDropEditProvider('typescript', { provideDocumentDropEdits: () => new vscode.DocumentDropEdit('dropped') }),
      vscode.languages.registerDocumentPasteEditProvider('typescript', { provideDocumentPasteEdits: () => [new vscode.DocumentPasteEdit('pasted')] }),
      vscode.languages.registerDeclarationProvider('typescript', { provideDeclaration: () => new vscode.Location(baseU, new vscode.Range(0, 0, 0, 1)) }),
    ];
    assert((await rpc.handleIncomingRequest('languages.provideDocumentSymbols', { providerId: 'typescript', uri: 'file:///proj/demo.ts' })).length === 1, 'provideDocumentSymbols failed');
    assert((await rpc.handleIncomingRequest('languages.provideWorkspaceSymbols', { providerId: '*', query: 'MyClass' }))[0].name === 'MyClass', 'provideWorkspaceSymbols failed');
    assert((await rpc.handleIncomingRequest('languages.provideDocumentHighlights', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 } })).length === 1, 'provideDocumentHighlights failed');
    assert((await rpc.handleIncomingRequest('languages.provideDocumentRangeFormattingEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', range: { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } } })).length === 1, 'provideDocumentRangeFormattingEdits failed');
    assert((await rpc.handleIncomingRequest('languages.provideOnTypeFormattingEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 1 }, ch: ';' }))[0].newText === ';', 'provideOnTypeFormattingEdits failed');
    assert((await rpc.handleIncomingRequest('languages.provideFoldingRanges', { providerId: 'typescript', uri: 'file:///proj/demo.ts' })).length === 1, 'provideFoldingRanges failed');
    assert((await rpc.handleIncomingRequest('languages.provideSelectionRanges', { providerId: 'typescript', uri: 'file:///proj/demo.ts', positions: [{ line: 0, character: 1 }] })).length === 1, 'provideSelectionRanges failed');
    assert((await rpc.handleIncomingRequest('languages.provideLinkedEditingRanges', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 1 } })).ranges.length === 1, 'provideLinkedEditingRanges failed');
    assert((await rpc.handleIncomingRequest('languages.provideDocumentColors', { providerId: 'typescript', uri: 'file:///proj/demo.ts' })).length === 1, 'provideDocumentColors failed');
    assert((await rpc.handleIncomingRequest('languages.provideColorPresentations', { providerId: 'typescript', uri: 'file:///proj/demo.ts', color: { red: 1, green: 0, blue: 0, alpha: 1 }, range: { start: { line: 0, character: 0 }, end: { line: 0, character: 7 } } }))[0].label === '#ff0000', 'provideColorPresentations failed');
    assert((await rpc.handleIncomingRequest('languages.provideEvaluatableExpression', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 } })).expression === 'foo', 'provideEvaluatableExpression failed');
    assert((await rpc.handleIncomingRequest('languages.provideInlineValues', { providerId: 'typescript', uri: 'file:///proj/demo.ts', viewPort: { start: { line: 0, character: 0 }, end: { line: 1, character: 0 } } }))[0].text === 'x = 1', 'provideInlineValues failed');
    assert((await rpc.handleIncomingRequest('languages.provideDocumentDropEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 }, dataTransfer: { 'text/plain': 'hi' } })).insertText === 'dropped', 'provideDocumentDropEdits failed');
    assert((await rpc.handleIncomingRequest('languages.provideDocumentPasteEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', ranges: [{ start: { line: 0, character: 0 }, end: { line: 0, character: 0 } }], dataTransfer: { 'text/plain': 'hi' } }))[0].insertText === 'pasted', 'provideDocumentPasteEdits failed');
    assert((await rpc.handleIncomingRequest('languages.provideDeclaration', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 } })).uri instanceof vscode.Uri, 'provideDeclaration failed');
    pDisps.forEach((d) => d.dispose());

    const langList = await vscode.languages.getLanguages();
    assert(langList.includes('rust') && langList.includes('typescript'), 'languages.getLanguages failed');
    const langCfgDisp = vscode.languages.setLanguageConfiguration('rust', { wordPattern: /\w+/ });
    langCfgDisp.dispose();
    const langStatus = vscode.languages.createLanguageStatusItem('ra.status', 'rust');
    langStatus.text = 'rust-analyzer';
    langStatus.severity = vscode.LanguageStatusSeverity.Information;
    langStatus.dispose();

    // 3. vscode.comments namespace
    const commentCtrl = vscode.comments.createCommentController('pr-review', 'PR Review');
    commentCtrl.commentingRangeProvider = {
      provideCommentingRanges(doc, tok) {
        assert(doc.uri instanceof vscode.Uri && tok && typeof tok.onCancellationRequested === 'function', 'commentingRangeProvider args invalid');
        return [new vscode.Range(0, 0, 2, 0)];
      },
    };
    const thread = commentCtrl.createCommentThread(vscode.Uri.file('/proj/demo.ts'), new vscode.Range(0, 0, 0, 5), [
      { body: new vscode.MarkdownString('Looks good!'), mode: vscode.CommentMode.Preview, author: { name: 'Alice' } },
    ]);
    thread.collapsibleState = vscode.CommentThreadCollapsibleState.Expanded;
    thread.state = vscode.CommentThreadState.Resolved;
    const reply = new vscode.CommentReply('Thanks!', thread);
    assert(reply.text === 'Thanks!' && reply.thread === thread, 'CommentReply failed');
    const commentRanges = await rpc.handleIncomingRequest('comments.provideCommentingRanges', {
      controllerId: 'pr-review',
      uri: 'file:///proj/demo.ts',
    });
    assert(Array.isArray(commentRanges) && commentRanges.length === 1, 'comments.provideCommentingRanges failed');
    thread.dispose();
    commentCtrl.dispose();

    // 4. vscode.window M2.3 APIs (withProgress, QuickPick/InputBox, Decorations, Providers, tabGroups, theme, state, Pty, StatusBar, TreeView)
    const savedCallM23 = rpc.call;
    const m23Rpcs = [];
    try {
      rpc.call = async (method, params) => {
        m23Rpcs.push({ method, params });
        if (method === 'window.showOpenDialog') return ['file:///picked/a.rs', 'file:///picked/b.rs'];
        if (method === 'window.showSaveDialog') return 'file:///saved/out.rs';
        if (method === 'window.showWorkspaceFolderPick') return { uri: 'file:///ws/one', name: 'one', index: 0 };
        if (method === 'window.insertSnippet') return true;
        if (method === 'window.setTextEditorEol') return true;
        if (method === 'workspace.applyEdit') return true;
        if (method === 'env.asExternalUri') return 'https://forwarded.local/port/3000';
        if (method === 'debug.customRequest') return { ok: true, cmd: params.command };
        return null;
      };

      const progResult = await vscode.window.withProgress(
        { location: vscode.ProgressLocation.Notification, title: 'Indexing', cancellable: true },
        async (progress, token) => {
          progress.report({ message: '50%', increment: 50 });
          assert(typeof token.onCancellationRequested === 'function', 'withProgress token missing');
          return 'indexed';
        }
      );
      assert(progResult === 'indexed', 'withProgress return value mismatch');
      assert(
        m23Rpcs.some((r) => r.method === 'window.startProgress') &&
        m23Rpcs.some((r) => r.method === 'window.reportProgress' && r.params.increment === 50) &&
        m23Rpcs.some((r) => r.method === 'window.endProgress'),
        'withProgress RPC lifecycle missing'
      );

      const sbmDisp = vscode.window.setStatusBarMessage('Working...', 50);
      assert(m23Rpcs.some((r) => r.method === 'window.setStatusBarMessage' && r.params.text === 'Working...'), 'setStatusBarMessage RPC missing');
      sbmDisp.dispose();
      assert(m23Rpcs.some((r) => r.method === 'window.clearStatusBarMessage'), 'clearStatusBarMessage RPC missing');

      const openedUris = await vscode.window.showOpenDialog({ canSelectMany: true });
      assert(Array.isArray(openedUris) && openedUris.length === 2 && openedUris[0] instanceof vscode.Uri, 'showOpenDialog failed');
      const savedUri = await vscode.window.showSaveDialog({ saveLabel: 'Export' });
      assert(savedUri instanceof vscode.Uri && savedUri.path === '/saved/out.rs', 'showSaveDialog failed');
      const pickedFolder = await vscode.window.showWorkspaceFolderPick({ placeHolder: 'Pick folder' });
      assert(pickedFolder && pickedFolder.uri instanceof vscode.Uri && pickedFolder.name === 'one', 'showWorkspaceFolderPick failed');

      // createQuickPick + createInputBox full interactive flow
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
      assert(qpBtnTriggered && qpItemBtnTriggered && qpAccepted && qp.selectedItems[0].label === 'Alpha', 'createQuickPick interactive flow failed');
      qp.dispose();

      const ib = vscode.window.createInputBox();
      ib.validationMessage = 'Too short';
      let ibVal = '';
      ib.onDidChangeValue((v) => { ibVal = v; });
      ib.show();
      rpc.dispatchNotification('window.quickInputEvent', { id: ib._id, event: 'didChangeValue', value: 'hello' });
      assert(ibVal === 'hello' && ib.value === 'hello', 'createInputBox interactive flow failed');
      ib.dispose();

      // Decorations + TextEditor methods + registerTextEditorCommand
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
      assert(actEd.document.eol === vscode.EndOfLine.CRLF, 'TextEditor.edit setEndOfLine failed');
      const plainEditCountBefore = m23Rpcs.filter((r) => r.method === 'workspace.applyEdit').length;
      const plainEditOk = await actEd.edit((b) => {
        b.insert({ line: 2, character: 4 }, 'ins');
        b.replace({ start: { line: 1, character: 0 }, end: { line: 1, character: 3 } }, 'rep');
        b.delete({ start: { line: 0, character: 1 }, end: { line: 0, character: 2 } });
      });
      assert(plainEditOk === true, 'TextEditor.edit plain object locations failed');
      const applyEditRpcs = m23Rpcs.filter((r) => r.method === 'workspace.applyEdit');
      assert(applyEditRpcs.length === plainEditCountBefore + 1, 'Expected one workspace.applyEdit RPC for plain edits');
      const plainEdits = applyEditRpcs[applyEditRpcs.length - 1].params.edit.changes['file:///proj/demo.ts'];
      assert(Array.isArray(plainEdits) && plainEdits.length === 3, 'Expected 3 text edits in plain object edit test');
      assert(
        plainEdits[0].range.start.line === 2 && plainEdits[0].range.start.character === 4 &&
        plainEdits[0].range.end.line === 2 && plainEdits[0].range.end.character === 4 &&
        plainEdits[0].newText === 'ins',
        'TextEditor.edit plain insert coordinates mismatch: ' + JSON.stringify(plainEdits[0])
      );
      assert(
        plainEdits[1].range.start.line === 1 && plainEdits[1].range.start.character === 0 &&
        plainEdits[1].range.end.line === 1 && plainEdits[1].range.end.character === 3 &&
        plainEdits[1].newText === 'rep',
        'TextEditor.edit plain replace coordinates mismatch: ' + JSON.stringify(plainEdits[1])
      );
      assert(
        plainEdits[2].range.start.line === 0 && plainEdits[2].range.start.character === 1 &&
        plainEdits[2].range.end.line === 0 && plainEdits[2].range.end.character === 2 &&
        plainEdits[2].newText === '',
        'TextEditor.edit plain delete coordinates mismatch: ' + JSON.stringify(plainEdits[2])
      );
      assert(m23Rpcs.some((r) => r.method === 'window.setTextEditorDecorations' && r.params.key === decType.key), 'setDecorations RPC missing');
      assert(m23Rpcs.some((r) => r.method === 'window.revealTextEditorRange'), 'revealRange RPC missing');
      decType.dispose();

      const teCmdDisp = vscode.commands.registerTextEditorCommand('m23.edCmd', (ed, edit, tag) => {
        edit.insert(new vscode.Position(0, 0), tag);
        return ed.document.languageId + ':' + tag;
      });
      const teCmdOut = await vscode.commands.executeCommand('m23.edCmd', '//hi');
      assert(teCmdOut === 'typescript://hi', 'registerTextEditorCommand failed: ' + teCmdOut);
      teCmdDisp.dispose();

      // Window providers
      let handledUriStr = '';
      const uriHDisp = vscode.window.registerUriHandler({ handleUri(u) { handledUriStr = u.toString(); } });
      await rpc.handleIncomingRequest('window.handleUri', { uri: 'rustcode://pub.ext/auth?code=99' });
      assert(handledUriStr === 'rustcode://pub.ext/auth?code=99', 'registerUriHandler failed');
      uriHDisp.dispose();

      const tlpDisp = vscode.window.registerTerminalLinkProvider({
        provideTerminalLinks: () => [new vscode.TerminalLink(0, 5, 'Open')],
        handleTerminalLink: () => 'opened',
      });
      const tppDisp = vscode.window.registerTerminalProfileProvider('my.shell', {
        provideTerminalProfile: () => new vscode.TerminalProfile({ name: 'MyShell' }),
      });
      const profRes = await rpc.handleIncomingRequest('window.provideTerminalProfile', { id: 'my.shell' });
      assert(profRes && profRes.options.name === 'MyShell', 'registerTerminalProfileProvider failed');
      tlpDisp.dispose();
      tppDisp.dispose();

      const fdpDisp = vscode.window.registerFileDecorationProvider({
        provideFileDecoration: (u) => new vscode.FileDecoration('M', u.path),
      });
      const fdRes = await rpc.handleIncomingRequest('window.provideFileDecoration', { uri: 'file:///proj/demo.ts' });
      assert(fdRes && fdRes.badge === 'M', 'registerFileDecorationProvider failed');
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
      assert(restoredWv && restoredWv.html === '<p>ok</p>', 'registerWebviewPanelSerializer failed');
      wpsDisp.dispose();

      // tabGroups, activeColorTheme, window.state
      let themeChanged = null;
      const thDisp = vscode.window.onDidChangeActiveColorTheme((t) => { themeChanged = t.kind; });
      rpc.dispatchNotification('window.onDidChangeActiveColorTheme', { kind: vscode.ColorThemeKind.Light });
      assert(vscode.window.activeColorTheme.kind === vscode.ColorThemeKind.Light && themeChanged === vscode.ColorThemeKind.Light, 'activeColorTheme failed');
      thDisp.dispose();

      let winFocused = true;
      const wsDisp = vscode.window.onDidChangeWindowState((s) => { winFocused = s.focused; });
      rpc.dispatchNotification('window.onDidChangeWindowState', { focused: false, active: false });
      assert(vscode.window.state.focused === false && winFocused === false, 'window.state failed');
      wsDisp.dispose();

      rpc.dispatchNotification('window.onDidChangeTabGroups', {
        all: [{ isActive: true, viewColumn: 1, tabs: [{ id: 't1', label: 'demo.ts', isActive: true, input: { kind: 'text', uri: 'file:///proj/demo.ts' } }] }],
      });
      assert(vscode.window.tabGroups.activeTabGroup.tabs.length === 1 && vscode.window.tabGroups.activeTabGroup.activeTab.input instanceof vscode.TabInputText, 'tabGroups failed');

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
      assert(vscode.window.terminals.includes(ptyTerm) && vscode.window.activeTerminal === ptyTerm, 'terminals/activeTerminal tracking failed');
      let termData = '';
      const wdDisp = vscode.window.onDidWriteTerminalData((e) => { termData += e.data; });
      ptyWriteEmitter.fire('hello pty');
      assert(termData === 'hello pty', 'Pseudoterminal onDidWrite failed');
      await rpc.handleIncomingRequest('window.ptyHandleInput', { id: ptyTerm.id, data: 'ls\r' });
      assert(ptyReceivedInput === 'ls\r', 'Pseudoterminal handleInput RPC failed');
      ptyTerm.dispose();
      wdDisp.dispose();

      // StatusBarItem(id, alignment, priority) + backgroundColor/color/name
      const sb = vscode.window.createStatusBarItem('ext.sb', vscode.StatusBarAlignment.Right, 100);
      sb.name = 'Ext Status';
      sb.text = '$(check) OK';
      sb.color = new vscode.ThemeColor('statusBarItem.warningForeground');
      sb.backgroundColor = new vscode.ThemeColor('statusBarItem.warningBackground');
      sb.show();
      assert(
        sb.id === 'ext.sb' &&
        m23Rpcs.some((r) => r.method === 'window.setStatusBarItem' && r.params.id === 'ext.sb' && r.params.backgroundColor && r.params.backgroundColor.id === 'statusBarItem.warningBackground'),
        'StatusBarItem(id, alignment, priority) failed'
      );
      sb.dispose();

      // TreeView reveal + metadata + selection/checkbox events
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
      assert(m23Rpcs.some((r) => r.method === 'treeView.reveal' && r.params.elementId === tvItems[0].id), 'TreeView.reveal failed');
      let tvSelected = null;
      tv.onDidChangeSelection((e) => { tvSelected = e.selection; });
      rpc.dispatchNotification('treeView.onDidChangeSelection.m23.tree', { selection: [tvItems[0].id] });
      assert(tvSelected && tvSelected[0] === tvNode, 'TreeView selection revival failed');
      tv.dispose();

      // 5. vscode.workspace M2.3 APIs (FileSystemWatcher, onWillSaveTextDocument, file ops, incremental changes, async-safe inspect, custom-scheme fs)
      const watcher = vscode.workspace.createFileSystemWatcher('**/*.ts', false, false, true);
      const watchedEvents = [];
      watcher.onDidCreate((u) => watchedEvents.push(['create', u.toString()]));
      watcher.onDidChange((u) => watchedEvents.push(['change', u.toString()]));
      watcher.onDidDelete((u) => watchedEvents.push(['delete', u.toString()]));
      rpc.dispatchNotification('workspace.fileSystemWatcherEvent', { id: watcher._id, type: 'create', uri: 'file:///proj/a.ts' });
      rpc.dispatchNotification('workspace.fileSystemWatcherEvent', { id: watcher._id, type: 'delete', uri: 'file:///proj/a.ts' });
      assert(watchedEvents.length === 1 && watchedEvents[0][0] === 'create', 'createFileSystemWatcher event/ignoreDelete failed');
      watcher.dispose();

      const willSaveDisp = vscode.workspace.onWillSaveTextDocument((e) => {
        e.waitUntil(Promise.resolve([vscode.TextEdit.insert(new vscode.Position(0, 0), '// formatted\n')]));
      });
      const willSaveRes = await rpc.handleIncomingRequest('workspace.willSaveTextDocument', {
        uri: 'file:///proj/demo.ts',
        reason: vscode.TextDocumentSaveReason.Manual,
      });
      assert(willSaveRes && willSaveRes.edits.length === 1 && willSaveRes.edits[0].newText === '// formatted\n', 'onWillSaveTextDocument waitUntil failed');
      willSaveDisp.dispose();

      const willCreateDisp = vscode.workspace.onWillCreateFiles((e) => {
        const we = new vscode.WorkspaceEdit();
        we.insert(e.files[0], new vscode.Position(0, 0), '// header');
        e.waitUntil(Promise.resolve(we));
      });
      const willCreateRes = await rpc.handleIncomingRequest('workspace.willCreateFiles', { files: ['file:///proj/created.ts'] });
      assert(willCreateRes && willCreateRes.edits.length === 1, 'onWillCreateFiles waitUntil failed');
      willCreateDisp.dispose();

      // Incremental onDidChangeTextDocument contentChanges
      let lastChangeEv = null;
      const chgDisp = vscode.workspace.onDidChangeTextDocument((ev) => { lastChangeEv = ev; });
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
      assert(lastChangeEv && lastChangeEv.document.getText() === 'hello rustcode' && lastChangeEv.contentChanges[0].range instanceof vscode.Range, 'Incremental onDidChangeTextDocument failed');
      chgDisp.dispose();

      // Async-safe WorkspaceConfiguration.inspect (no sync handler!) + overrideInLanguage
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['*'],
        config: { editor: { tabSize: 2 }, '[rust]': { 'editor.tabSize': 4 } },
        defaults: { editor: { tabSize: 4 } },
        globalConfig: { editor: { tabSize: 2 }, '[rust]': { 'editor.tabSize': 4 } },
        workspaceConfig: { editor: { tabSize: 8 } },
      });
      const cfg = vscode.workspace.getConfiguration('editor', { languageId: 'rust' });
      const insp = cfg.inspect('tabSize');
      assert(
        insp.defaultValue === 4 &&
        insp.globalValue === 2 &&
        insp.workspaceValue === 8 &&
        insp.globalLanguageValue === 4,
        'Async-safe WorkspaceConfiguration.inspect failed: ' + JSON.stringify(insp)
      );
      await cfg.update('tabSize', 4, vscode.ConfigurationTarget.Global, true);
      assert(m23Rpcs.some((r) => r.method === 'workspace.updateConfiguration' && r.params.overrideInLanguage === true), 'overrideInLanguage not forwarded');

      // Custom-scheme RPC routing for ALL workspace.fs methods (remote scheme not registered locally)
      await vscode.workspace.fs.createDirectory(vscode.Uri.parse('remote-vfs://srv/dir'));
      await vscode.workspace.fs.delete(vscode.Uri.parse('remote-vfs://srv/dir/a'), { recursive: true });
      await vscode.workspace.fs.rename(vscode.Uri.parse('remote-vfs://srv/a'), vscode.Uri.parse('remote-vfs://srv/b'), { overwrite: true });
      await vscode.workspace.fs.copy(vscode.Uri.parse('remote-vfs://srv/b'), vscode.Uri.parse('remote-vfs://srv/c'), { overwrite: true });
      assert(
        m23Rpcs.some((r) => r.method === 'workspace.fs.createDirectory' && r.params.uri === 'remote-vfs://srv/dir') &&
        m23Rpcs.some((r) => r.method === 'workspace.fs.delete' && r.params.uri === 'remote-vfs://srv/dir/a') &&
        m23Rpcs.some((r) => r.method === 'workspace.fs.rename' && r.params.source === 'remote-vfs://srv/a') &&
        m23Rpcs.some((r) => r.method === 'workspace.fs.copy' && r.params.source === 'remote-vfs://srv/b'),
        'Custom-scheme workspace.fs RPC routing incomplete'
      );

      // 6. env, authentication, tasks, tests coverage + live TestItem sync, notebooks renderer messaging, scm, debug
      const extUri = await vscode.env.asExternalUri(vscode.Uri.parse('http://localhost:3000'));
      assert(extUri instanceof vscode.Uri && extUri.toString() === 'https://forwarded.local/port/3000', 'env.asExternalUri failed');
      let logLv = null;
      const llDisp = vscode.env.onDidChangeLogLevel((lv) => { logLv = lv; });
      rpc.dispatchNotification('env.onDidChangeLogLevel', { logLevel: vscode.LogLevel.Debug });
      assert(vscode.env.logLevel === vscode.LogLevel.Debug && logLv === vscode.LogLevel.Debug, 'env.logLevel failed');
      llDisp.dispose();

      // authentication.getSession full provider flow
      const authProvDisp = vscode.authentication.registerAuthenticationProvider('oauth-test', 'OAuth', {
        getSessions: () => [],
        createSession: (scopes) => ({ id: 's_created', accessToken: 'tok', account: { id: 'u1', label: 'dev' }, scopes }),
        removeSession: () => {},
      });
      const silentNone = await vscode.authentication.getSession('oauth-test', ['read'], { silent: true });
      assert(silentNone === undefined, 'authentication.getSession silent should return undefined');
      const createdSess = await vscode.authentication.getSession('oauth-test', ['read'], { createIfNone: true });
      assert(createdSess && createdSess.id === 's_created', 'authentication.getSession createIfNone failed');
      authProvDisp.dispose();

      // tasks.fetchTasks local provider invocation + CustomExecution handleInput
      let customTaskInput = '';
      const taskPDisp = vscode.tasks.registerTaskProvider('demo', {
        provideTasks: () => [new vscode.Task({ type: 'demo' }, vscode.TaskScope.Workspace, 'run-demo', 'demo', new vscode.CustomExecution(async () => ({
          onDidWrite: new vscode.EventEmitter().event,
          onDidClose: new vscode.EventEmitter().event,
          open() {},
          close() {},
          handleInput(d) { customTaskInput += d; },
        })))],
        resolveTask: (t) => t,
      });
      const fetchedTasks = await vscode.tasks.fetchTasks({ type: 'demo' });
      assert(fetchedTasks.length === 1 && fetchedTasks[0].name === 'run-demo', 'tasks.fetchTasks failed');
      const tExec = await vscode.tasks.executeTask(fetchedTasks[0]);
      await new Promise((r) => setTimeout(r, 15));
      await rpc.handleIncomingRequest('tasks.customExecutionInput', { id: tExec.id, data: 'y\n' });
      assert(customTaskInput === 'y\n', 'tasks CustomExecution handleInput failed');
      tExec.terminate();
      taskPDisp.dispose();

      // tests coverage APIs + live TestItem mutation sync
      const covCtrl = vscode.tests.createTestController('cov-ctrl', 'Cov');
      const covItem = covCtrl.createTestItem('t1', 'initial', vscode.Uri.file('/proj/demo.ts'));
      covCtrl.items.add(covItem);
      covItem.busy = true;
      covItem.label = 'updated-label';
      assert(m23Rpcs.some((r) => r.method === 'tests.updateTestItem' && r.params.patch.label === 'updated-label'), 'TestItem live field mutation sync failed');
      const fileCov = vscode.FileCoverage.fromDetails(vscode.Uri.file('/proj/demo.ts'), [
        new vscode.StatementCoverage(1, new vscode.Position(0, 0), [new vscode.BranchCoverage(1, new vscode.Position(0, 0), 'then'), new vscode.BranchCoverage(0, new vscode.Position(0, 5), 'else')]),
        new vscode.DeclarationCoverage('fnA', true, new vscode.Range(0, 0, 1, 0)),
      ]);
      assert(fileCov.statementCoverage.covered === 1 && fileCov.branchCoverage.covered === 1 && fileCov.branchCoverage.total === 2 && fileCov.declarationCoverage.covered === 1, 'FileCoverage.fromDetails failed');
      const covRun = covCtrl.createTestRun(new vscode.TestRunRequest());
      covRun.addCoverage(fileCov);
      assert(m23Rpcs.some((r) => r.method === 'tests.addCoverage'), 'TestRun.addCoverage RPC missing');
      covRun.end();
      covCtrl.dispose();

      // notebooks renderer messaging
      const rm = vscode.notebooks.createRendererMessaging('my.renderer');
      let rmGot = null;
      const rmSub = rm.onDidReceiveMessage((m) => { rmGot = m; });
      await rm.postMessage({ hello: 'renderer' });
      rpc.dispatchNotification('notebooks.onDidReceiveRendererMessage.my.renderer', { reply: 1 });
      assert(rmGot && rmGot.reply === 1 && m23Rpcs.some((r) => r.method === 'notebooks.postRendererMessage'), 'notebooks.createRendererMessaging failed');
      rmSub.dispose();

      // scm actionButton + historyProvider
      const sc2 = vscode.scm.createSourceControl('git2', 'Git2', vscode.Uri.file('/repo'));
      sc2.actionButton = { command: { title: 'Commit', command: 'git.commit' }, enabled: true };
      sc2.historyProvider = { provideHistoryItems: () => [{ id: 'abc123', message: 'init' }] };
      const histItems = await rpc.handleIncomingRequest('scm.provideHistoryItems', { providerId: 'git2' });
      assert(Array.isArray(histItems) && histItems[0].id === 'abc123', 'scm.historyProvider failed');
      sc2.dispose();

      // debug DataBreakpoint, activeStackItem, customRequest, tracker factory, inline adapter transport
      const dbp = new vscode.DataBreakpoint('x', 'addr:0x1', false, [vscode.DataBreakpointAccessType.Write], vscode.DataBreakpointAccessType.Write);
      assert(dbp.toJSON().kind === 'data' && dbp.dataId === 'addr:0x1', 'DataBreakpoint failed');
      rpc.dispatchNotification('debug.onDidStartDebugSession', { id: 'ds_1', type: 'node', name: 'App' });
      const custRes = await vscode.debug.activeDebugSession.customRequest('evaluate', { expression: '1+1' });
      assert(custRes && custRes.ok === true && custRes.cmd === 'evaluate', 'DebugSession.customRequest failed');
      rpc.dispatchNotification('debug.onDidChangeActiveStackItem', { sessionId: 'ds_1', threadId: 1, frameId: 2 });
      assert(vscode.debug.activeStackItem instanceof vscode.DebugStackFrame && vscode.debug.activeStackItem.frameId === 2, 'debug.activeStackItem failed');

      let trackerSawMsg = null;
      const trkDisp = vscode.debug.registerDebugAdapterTrackerFactory('node', {
        createDebugAdapterTracker: () => ({ onDidSendMessage(m) { trackerSawMsg = m; } }),
      });
      await rpc.handleIncomingRequest('debug.createDebugAdapterTracker', { debugType: 'node', session: { id: 'ds_1', type: 'node', name: 'App' } });
      await rpc.handleIncomingRequest('debug.trackerEvent', { sessionId: 'ds_1', event: 'onDidSendMessage', message: { seq: 7 } });
      assert(trackerSawMsg && trackerSawMsg.seq === 7, 'registerDebugAdapterTrackerFactory RPC failed');
      trkDisp.dispose();

      const inlineEmitter = new vscode.EventEmitter();
      let inlineGot = null;
      const inlineImpl = new vscode.DebugAdapterInlineImplementation({
        onDidSendMessage: inlineEmitter.event,
        handleMessage(msg) { inlineGot = msg; },
        dispose() {},
      });
      inlineEmitter.fire({ type: 'event', event: 'initialized' });
      assert(m23Rpcs.some((r) => r.method === 'debug.inlineAdapterMessage' && r.params.adapterId === inlineImpl.adapterId), 'DebugAdapterInlineImplementation outbound failed');
      await rpc.handleIncomingRequest('debug.sendInlineAdapterMessage', { adapterId: inlineImpl.adapterId, message: { command: 'threads' } });
      assert(inlineGot && inlineGot.command === 'threads', 'DebugAdapterInlineImplementation inbound failed');
      await rpc.handleIncomingRequest('debug.disposeInlineAdapter', { adapterId: inlineImpl.adapterId });
    } finally {
      rpc.call = savedCallM23;
    }
  }

  console.log('[Test] Testing Phase 2 live framed stdio wire-format (Uri JSON serialization + in-flight cancellation + real command result)...');
  {
    const { PassThrough } = require('stream');
    const hostToJs = new PassThrough();
    const jsToHost = new PassThrough();
    const receivedFrames = [];
    let readBuf = Buffer.alloc(0);

    jsToHost.on('data', (chunk) => {
      readBuf = Buffer.concat([readBuf, chunk]);
      while (true) {
        const sep = readBuf.indexOf('\r\n\r\n');
        if (sep === -1) break;
        const header = readBuf.subarray(0, sep).toString('utf8');
        const m = /Content-Length:\s*(\d+)/i.exec(header);
        const len = m ? parseInt(m[1], 10) : 0;
        if (readBuf.length < sep + 4 + len) break;
        const body = readBuf.subarray(sep + 4, sep + 4 + len).toString('utf8');
        readBuf = readBuf.subarray(sep + 4 + len);
        const msg = JSON.parse(body);
        receivedFrames.push(msg);
        // Respond to init-hook requests so pending calls resolve cleanly
        if (msg.type === 'request') {
          const resp = JSON.stringify({ type: 'response', id: msg.id, result: null, error: null });
          const buf = Buffer.from(resp, 'utf8');
          hostToJs.write(`Content-Length: ${buf.length}\r\n\r\n`);
          hostToJs.write(buf);
        }
      }
    });

    const sendToJs = (obj) => {
      const body = Buffer.from(JSON.stringify(obj), 'utf8');
      hostToJs.write(`Content-Length: ${body.length}\r\n\r\n`);
      hostToJs.write(body);
    };

    const waitForResponse = (id, timeoutMs = 2000) =>
      new Promise((resolve, reject) => {
        const started = Date.now();
        const tick = () => {
          const hit = receivedFrames.find((f) => f.type === 'response' && f.id === id);
          if (hit) return resolve(hit);
          if (Date.now() - started > timeoutMs) return reject(new Error('Timed out waiting for response ' + id));
          setTimeout(tick, 10);
        };
        tick();
      });

    rpc.startStdioTransport({ input: hostToJs, output: jsToHost, format: 'content-length', redirectConsole: false });
    const defDisp = vscode.languages.registerDefinitionProvider('rust', {
      provideDefinition(doc, pos, token) {
        assert(doc.uri instanceof vscode.Uri && pos instanceof vscode.Position && typeof token.onCancellationRequested === 'function', 'stdio provideDefinition args invalid');
        return [new vscode.Location(vscode.Uri.file('/wire/target.rs'), new vscode.Range(3, 0, 3, 10))];
      },
    });
    const cmdDisp = vscode.commands.registerCommand('wire.echoSum', (a, b) => ({ sum: a + b }));
    try {
      sendToJs({
        type: 'request',
        id: 901,
        method: 'languages.provideDefinition',
        params: { providerId: 'rust', uri: 'file:///wire/src.rs', position: { line: 0, character: 2 }, cancellationId: 'c901' },
      });
      const defResp = await waitForResponse(901);
      assert(
        defResp && !defResp.error && Array.isArray(defResp.result) &&
        defResp.result[0].uri === 'file:///wire/target.rs' &&
        defResp.result[0].range.start.line === 3,
        'Wire JSON Location.uri must serialize as string for Rust LspLocation serde: ' + JSON.stringify(defResp)
      );

      sendToJs({
        type: 'request',
        id: 902,
        method: 'commands.executeCommand',
        params: { command: 'wire.echoSum', args: [19, 23] },
      });
      const cmdResp = await waitForResponse(902);
      assert(cmdResp && !cmdResp.error && cmdResp.result && cmdResp.result.sum === 42, 'Wire commands.executeCommand must return real result');
    } finally {
      defDisp.dispose();
      cmdDisp.dispose();
      rpc.stopStdioTransport();
    }
  }

  console.log('[Test] Testing Phase 2 M2.4 real-VSIX compat fixes (CodeActionKind, CancellationError, QuickInputButtonLocation, WorkspaceConfiguration proxy + defaults)...');
  {
    // 1. CodeActionKind class (Prettier: CodeActionKind.SourceFixAll.append('prettier'))
    const prettierKind = vscode.CodeActionKind.SourceFixAll.append('prettier');
    assert(prettierKind instanceof vscode.CodeActionKind, 'append() should return CodeActionKind instance');
    assert(prettierKind.value === 'source.fixAll.prettier', 'append() value mismatch: ' + prettierKind.value);
    assert(vscode.CodeActionKind.Source.contains(prettierKind), 'Source should contain source.fixAll.prettier');
    assert(vscode.CodeActionKind.SourceFixAll.intersects(prettierKind), 'SourceFixAll should intersect source.fixAll.prettier');
    assert(!vscode.CodeActionKind.QuickFix.contains(prettierKind), 'QuickFix must not contain source.fixAll.prettier');
    assert(JSON.stringify(prettierKind) === '"source.fixAll.prettier"', 'CodeActionKind.toJSON must serialize to string');

    // 2. CancellationError class (vscode-languageclient: class LSPCancellationError extends vscode.CancellationError)
    class SubCancellationError extends vscode.CancellationError {
      constructor(data) {
        super();
        this.data = data;
      }
    }
    const cancelErr = new SubCancellationError({ retry: true });
    assert(cancelErr instanceof Error && cancelErr instanceof vscode.CancellationError, 'CancellationError inheritance failed');
    assert(cancelErr.name === 'Canceled' && cancelErr.data.retry === true, 'CancellationError fields mismatch');

    // 3. QuickInputButtonLocation enum (GitLens)
    assert(
      vscode.QuickInputButtonLocation.Title === 1 &&
      vscode.QuickInputButtonLocation.Inline === 2 &&
      vscode.QuickInputButtonLocation.Input === 3,
      'QuickInputButtonLocation enum values mismatch'
    );

    // 4. WorkspaceConfiguration direct property access + contributed dotted defaults (Error Lens, Todo Tree, Markdown All in One)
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
    assert(cfgRoot.enabled === true, 'Direct property access cfg.enabled failed');
    assert(cfgRoot.get('enabled') === true, 'cfg.get("enabled") failed');
    assert('enabled' in cfgRoot, '"enabled" in cfg failed');
    assert(Object.keys(cfgRoot).includes('enabled'), 'Object.keys(cfg) should include enabled');
    const cfgNested = vscode.workspace.getConfiguration('realVsixTest.nested');
    assert(
      cfgNested.tagGroups && Array.isArray(cfgNested.tagGroups.fix) && cfgNested.tagGroups.fix[0] === 'FIXME',
      'Direct property access cfg.tagGroups failed'
    );
    assert(cfgNested.maxCount === 42, 'Direct property access cfg.maxCount failed');
    const insp = cfgRoot.inspect('enabled');
    assert(insp && insp.defaultValue === true, 'inspect() should surface contributed defaultValue');

    // 5. Callable ThemeColor / ThemeIcon (Todo Tree invokes vscode.ThemeColor(...) without `new`)
    const tcNoNew = vscode.ThemeColor('editor.foreground');
    const tcWithNew = new vscode.ThemeColor('editor.background');
    assert(tcNoNew instanceof vscode.ThemeColor && tcNoNew.id === 'editor.foreground', 'ThemeColor without new failed');
    assert(tcWithNew instanceof vscode.ThemeColor && tcWithNew.id === 'editor.background', 'ThemeColor with new failed');
    const tiNoNew = vscode.ThemeIcon('bug');
    assert(tiNoNew instanceof vscode.ThemeIcon && tiNoNew.id === 'bug', 'ThemeIcon without new failed');

    // 6. Security regression (CWE-1321): config default expansion & deepMergeConfig must block prototype pollution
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
    assert(({}).polluted === undefined && Object.prototype.polluted === undefined, 'Object.prototype.polluted must remain undefined');
    assert(({}).polluted2 === undefined && Object.prototype.polluted2 === undefined, 'Object.prototype.polluted2 must remain undefined');
    const safeCfg = vscode.workspace.getConfiguration('safeProtoTest');
    assert(safeCfg.ok === true && safeCfg.fromHost === 7, 'Legitimate config keys must still merge cleanly after filtering unsafe keys');
  }

  console.log('[Test] Testing stdio transport EPIPE and destroyed-output shutdown safety...');
  {
    const { PassThrough } = require('stream');
    // 1. Async EPIPE on output stops transport cleanly and rejects pending calls without uncaught crash.
    const in1 = new PassThrough();
    const out1 = new PassThrough();
    rpc.startStdioTransport({ input: in1, output: out1, format: 'content-length', redirectConsole: false });
    const pending = rpc.call('window.getActiveTextEditor', {}, { timeoutMs: 2000 });
    const epipeErr = Object.assign(new Error('write EPIPE'), { code: 'EPIPE' });
    out1.emit('error', epipeErr);
    let caughtCode = null;
    try {
      await pending;
    } catch (err) {
      caughtCode = err && err.code;
    }
    assert(caughtCode === 'ERR_RPC_CLOSED', 'EPIPE must close transport and reject pending call with ERR_RPC_CLOSED, got: ' + caughtCode);
    assert(!rpc.isLiveStdioMode(), 'Transport must be inactive after EPIPE');

    // 2. Writing to an already-destroyed output rejects cleanly with ERR_RPC_CLOSED.
    const in2 = new PassThrough();
    const out2 = new PassThrough();
    rpc.startStdioTransport({ input: in2, output: out2, format: 'content-length', redirectConsole: false });
    out2.destroy();
    let destroyedCode = null;
    try {
      await rpc.call('workspace.isTrusted', {}, { timeoutMs: 2000 });
    } catch (err) {
      destroyedCode = err && err.code;
    }
    assert(destroyedCode === 'ERR_RPC_CLOSED', 'Destroyed output write must reject with ERR_RPC_CLOSED, got: ' + destroyedCode);
    assert(!rpc.isLiveStdioMode(), 'Transport must stop cleanly after writing to destroyed output');
  }

  console.log('All JavaScript extension host tests passed successfully!');
})();

function assert(condition, message) {
  if (!condition) {
    throw new Error('Assertion failed: ' + (message || ''));
  }
}
