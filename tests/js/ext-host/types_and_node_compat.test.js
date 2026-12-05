'use strict';

const { describe, test, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const nodeBuiltinPath = require('path');
const { PassThrough } = require('stream');

const { EXT_HOST_JS_DIR, loadNodeCompat, restoreRequireHook } = require('../helpers');

const vscode = require(nodeBuiltinPath.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(nodeBuiltinPath.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));
const EventEmitter = require(nodeBuiltinPath.join(EXT_HOST_JS_DIR, 'node-compat', 'events.js'));
const compatPath = require(nodeBuiltinPath.join(EXT_HOST_JS_DIR, 'node-compat', 'path.js'));
const nodeFs = require(nodeBuiltinPath.join(EXT_HOST_JS_DIR, 'node-compat', 'fs.js'));

afterEach(() => {
  rpc.setSyncHandler(null);
  rpc.stopStdioTransport();
  restoreRequireHook();
});

describe('vscode core types and enums', () => {
  test('Position, Range, and Uri basics', () => {
    const p1 = new vscode.Position(1, 5);
    const p2 = new vscode.Position(2, 0);
    assert.ok(p1.isBefore(p2), 'p1 should be before p2');
    assert.ok(!p1.isEqual(p2), 'p1 should not equal p2');

    const range = new vscode.Range(p1, p2);
    assert.ok(!range.isEmpty, 'range should not be empty');
    assert.ok(!range.isSingleLine, 'range should not be single line');
    assert.ok(range.contains(new vscode.Position(1, 10)), 'range should contain (1, 10)');

    const uri = vscode.Uri.file('/path/to/file.rs');
    assert.strictEqual(uri.fsPath, '/path/to/file.rs', 'Uri fsPath mismatch');
  });

  test('Uri Windows drive, UNC, percent-decoding, query/fragment, non-authority schemes, joinPath, with, and isUri', () => {
    const winUri = vscode.Uri.file('C:\\workspace\\src\\lib.rs');
    assert.strictEqual(winUri.path, '/C:/workspace/src/lib.rs');
    assert.strictEqual(winUri.toString(), 'file:///C:/workspace/src/lib.rs');
    assert.strictEqual(winUri.fsPath, 'C:\\workspace\\src\\lib.rs');

    const parsedWinUri = vscode.Uri.parse('file:///C:/workspace/src/lib.rs');
    assert.strictEqual(parsedWinUri.fsPath, 'C:\\workspace\\src\\lib.rs');

    const uncUri = vscode.Uri.file('\\\\server\\share\\dir\\app.rs');
    assert.strictEqual(uncUri.toString(), 'file://server/share/dir/app.rs');
    assert.strictEqual(uncUri.fsPath, '\\\\server\\share\\dir\\app.rs');

    const winParsed = vscode.Uri.parse('C:\\Users\\Alice\\my file.rs');
    assert.strictEqual(winParsed.scheme, 'file');
    assert.strictEqual(winParsed.fsPath, 'C:\\Users\\Alice\\my file.rs');
    const pctWin = vscode.Uri.parse('file:///C:/my%20dir/100%25.rs');
    assert.strictEqual(pctWin.fsPath, 'C:\\my dir\\100%.rs');
    const pctPosix = vscode.Uri.parse('file:///tmp/my%20file.rs');
    assert.strictEqual(pctPosix.fsPath, '/tmp/my file.rs');

    const qfUri = vscode.Uri.parse('https://example.com/docs?q=1&b=2#sec');
    assert.strictEqual(qfUri.query, 'q=1&b=2');
    assert.strictEqual(qfUri.fragment, 'sec');
    assert.strictEqual(qfUri.toString(), 'https://example.com/docs?q=1&b=2#sec');

    const roundtrip = vscode.Uri.parse(vscode.Uri.parse('C:\\my file%.rs').toString()).fsPath;
    assert.strictEqual(roundtrip, 'C:\\my file%.rs');
    assert.strictEqual(vscode.Uri.parse('file:///C:/my%20file%25.rs').fsPath, 'C:\\my file%.rs');
    assert.strictEqual(vscode.Uri.parse('file:///c%3A/my%20file%25.rs').fsPath, 'c:\\my file%.rs');
    assert.strictEqual(vscode.Uri.parse('file:///C:/my%20file%.rs').fsPath, 'C:\\my file%.rs');

    const untitledUri = vscode.Uri.parse('untitled:Untitled-1');
    assert.strictEqual(untitledUri.toString(), 'untitled:Untitled-1');
    const reparsedUntitled = vscode.Uri.parse(untitledUri.toString());
    assert.strictEqual(reparsedUntitled.scheme, 'untitled');
    assert.strictEqual(reparsedUntitled.authority, '');
    assert.strictEqual(reparsedUntitled.path, 'Untitled-1');

    const mailtoUri = vscode.Uri.parse('mailto:user@example.com');
    assert.strictEqual(mailtoUri.toString(), 'mailto:user@example.com');
    const mailtoQueryUri = vscode.Uri.parse('mailto:user@example.com?subject=hi#frag');
    assert.strictEqual(mailtoQueryUri.toString(), 'mailto:user@example.com?subject=hi#frag');

    assert.strictEqual(vscode.Uri.parse('file:///C:/a').toString(), 'file:///C:/a');
    assert.strictEqual(vscode.Uri.parse('http://example.com/a').toString(), 'http://example.com/a');

    const baseU = vscode.Uri.file('/workspace/project');
    assert.strictEqual(vscode.Uri.isUri(baseU), true);
    assert.strictEqual(vscode.Uri.isUri({ scheme: 'file' }), false);
    const joinedU = vscode.Uri.joinPath(baseU, 'src', '../lib', 'index.ts');
    assert.strictEqual(joinedU.path, '/workspace/project/lib/index.ts');
    const winU = vscode.Uri.joinPath(vscode.Uri.file('C:\\work\\app'), '..', '..', 'top.txt');
    assert.strictEqual(winU.path, '/C:/top.txt');
    const modU = joinedU.with({ scheme: 'git', query: 'ref=HEAD', fragment: 'L10' });
    assert.strictEqual(modU.scheme, 'git');
    assert.strictEqual(modU.query, 'ref=HEAD');
    assert.strictEqual(modU.fragment, 'L10');
  });

  test('vscode.EventEmitter handles thisArgs, disposables, falsy thisArgs, and sibling disposal', () => {
    const vsEmitter = new vscode.EventEmitter();
    const vsReceived = [];
    const vsDisposables = [];
    const vsSub = vsEmitter.event(function (val) {
      vsReceived.push(this.prefix + ':' + val);
    }, { prefix: 'ok' }, vsDisposables);
    assert.strictEqual(vsDisposables.length, 1);
    vsEmitter.fire('one');
    vsSub.dispose();
    vsEmitter.fire('two');
    assert.deepStrictEqual(vsReceived, ['ok:one']);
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
    assert.deepStrictEqual(siblingLog, ['0:x']);
    siblingEmitter.dispose();
  });

  test('TextEdit, WorkspaceEdit, file ops, CodeAction, CodeActionKind, CancellationError, ThemeColor/ThemeIcon, and enums', () => {
    const uri = vscode.Uri.file('/path/to/file.rs');
    const range = new vscode.Range(new vscode.Position(1, 5), new vscode.Position(2, 0));

    const edit1 = vscode.TextEdit.replace(range, 'replacement text');
    assert.strictEqual(edit1.newText, 'replacement text');

    const wsEdit = new vscode.WorkspaceEdit();
    wsEdit.set(uri, [edit1]);
    assert.ok(wsEdit.has(uri));
    assert.strictEqual(wsEdit.get(uri).length, 1);

    const action = new vscode.CodeAction('Fix issue', vscode.CodeActionKind.QuickFix);
    assert.strictEqual(action.title, 'Fix issue');
    assert.strictEqual(action.kind, vscode.CodeActionKind.QuickFix);
    assert.strictEqual(action.kind.value, 'quickfix');
    action.edit = wsEdit;

    // CodeActionKind.append / contains / intersects / toJSON
    const prettierKind = vscode.CodeActionKind.SourceFixAll.append('prettier');
    assert.ok(prettierKind instanceof vscode.CodeActionKind);
    assert.strictEqual(prettierKind.value, 'source.fixAll.prettier');
    assert.ok(vscode.CodeActionKind.Source.contains(prettierKind));
    assert.ok(vscode.CodeActionKind.SourceFixAll.intersects(prettierKind));
    assert.ok(!vscode.CodeActionKind.QuickFix.contains(prettierKind));
    assert.strictEqual(JSON.stringify(prettierKind), '"source.fixAll.prettier"');

    // CancellationError subclassing
    class SubCancellationError extends vscode.CancellationError {
      constructor(data) {
        super();
        this.data = data;
      }
    }
    const cancelErr = new SubCancellationError({ retry: true });
    assert.ok(cancelErr instanceof Error && cancelErr instanceof vscode.CancellationError);
    assert.strictEqual(cancelErr.name, 'Canceled');
    assert.strictEqual(cancelErr.data.retry, true);

    // QuickInputButtonLocation enum
    assert.strictEqual(vscode.QuickInputButtonLocation.Title, 1);
    assert.strictEqual(vscode.QuickInputButtonLocation.Inline, 2);
    assert.strictEqual(vscode.QuickInputButtonLocation.Input, 3);

    // Callable ThemeColor / ThemeIcon (with and without `new`)
    const tcNoNew = vscode.ThemeColor('editor.foreground');
    const tcWithNew = new vscode.ThemeColor('editor.background');
    assert.ok(tcNoNew instanceof vscode.ThemeColor && tcNoNew.id === 'editor.foreground');
    assert.ok(tcWithNew instanceof vscode.ThemeColor && tcWithNew.id === 'editor.background');
    const tiNoNew = vscode.ThemeIcon('bug');
    assert.ok(tiNoNew instanceof vscode.ThemeIcon && tiNoNew.id === 'bug');

    // WorkspaceEdit file operations
    const fileEdit = new vscode.WorkspaceEdit();
    fileEdit.createFile(vscode.Uri.file('/workspace/new.txt'), { overwrite: true });
    fileEdit.renameFile(vscode.Uri.file('/workspace/old.txt'), vscode.Uri.file('/workspace/renamed.txt'));
    fileEdit.deleteFile(vscode.Uri.file('/workspace/dead.txt'), { recursive: true });
    const fileEditJson = fileEdit.toJSON();
    assert.strictEqual(fileEdit.size, 3);
    assert.strictEqual(fileEditJson.fileOperations.length, 3);
    assert.strictEqual(fileEditJson.fileOperations[1].kind, 'rename');

    // Enums & data types
    assert.strictEqual(vscode.TreeItemCollapsibleState.None, 0);
    assert.strictEqual(vscode.TreeItemCollapsibleState.Collapsed, 1);
    assert.strictEqual(vscode.TreeItemCollapsibleState.Expanded, 2);
    assert.strictEqual(vscode.ConfigurationTarget.Global, 1);
    assert.strictEqual(vscode.ConfigurationTarget.Workspace, 2);
    assert.strictEqual(vscode.ConfigurationTarget.WorkspaceFolder, 3);
    assert.strictEqual(vscode.EndOfLine.LF, 1);
    assert.strictEqual(vscode.EndOfLine.CRLF, 2);
    assert.strictEqual(vscode.LogLevel.Trace, 1);
    assert.strictEqual(vscode.LogLevel.Error, 5);
    assert.strictEqual(vscode.FileChangeType.Created, 2);
    assert.strictEqual(vscode.FileChangeType.Deleted, 3);
    assert.strictEqual(vscode.TreeItemCheckboxState.Checked, 1);
    assert.strictEqual(vscode.UIKind.Desktop, 1);
    assert.strictEqual(vscode.UIKind.Web, 2);

    const baseU = vscode.Uri.file('/workspace/project');
    const docSym = new vscode.DocumentSymbol('myFn', 'fn()', vscode.SymbolKind.Function, new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 3, 0, 7));
    const symInfo = new vscode.SymbolInformation('myFn', vscode.SymbolKind.Function, 'mod', new vscode.Location(baseU, new vscode.Range(0, 0, 0, 4)));
    assert.strictEqual(docSym.name, 'myFn');
    assert.strictEqual(symInfo.toJSON().location.uri, 'file:///workspace/project');

    const compList = new vscode.CompletionList([new vscode.CompletionItem('foo', vscode.CompletionItemKind.Function)], true);
    assert.strictEqual(compList.isIncomplete, true);
    assert.strictEqual(compList.items.length, 1);

    const diagRel = new vscode.DiagnosticRelatedInformation(new vscode.Location(baseU, new vscode.Range(0, 0, 0, 1)), 'declared here');
    assert.strictEqual(vscode.DiagnosticTag.Unnecessary, 1);
    assert.strictEqual(diagRel.toJSON().message, 'declared here');
    assert.strictEqual(vscode.ProgressLocation.Notification, 15);
    assert.strictEqual(vscode.QuickPickItemKind.Separator, -1);
    assert.strictEqual(vscode.QuickInputButtons.Back.tooltip, 'Back');
    assert.strictEqual(vscode.ColorThemeKind.Dark, 2);
    assert.strictEqual(vscode.ExtensionMode.Production, 1);
    assert.strictEqual(vscode.ExtensionKind.Workspace, 2);
    assert.strictEqual(new vscode.FileDecoration('M', 'Modified', new vscode.ThemeColor('gitDecoration.modifiedResourceForeground')).badge, 'M');
    assert.strictEqual(new vscode.FoldingRange(0, 5, vscode.FoldingRangeKind.Region).kind, 3);
    assert.strictEqual(new vscode.DocumentHighlight(new vscode.Range(0, 0, 0, 3), vscode.DocumentHighlightKind.Write).kind, 2);
    assert.strictEqual(new vscode.Color(1, 0.5, 0, 1).green, 0.5);
    assert.strictEqual(new vscode.ColorPresentation('#ff8000').label, '#ff8000');
  });

  test('runtime export surface across vscode namespaces, types, rpc-bridge, and node-compat', () => {
    // Core namespaces & functions
    assert.strictEqual(typeof vscode.commands.registerCommand, 'function');
    assert.strictEqual(typeof vscode.window.showInformationMessage, 'function');
    assert.strictEqual(typeof vscode.window.createOutputChannel, 'function');
    assert.strictEqual(typeof vscode.window.createTerminal, 'function');
    assert.strictEqual(typeof vscode.window.createTreeView, 'function');
    assert.strictEqual(typeof vscode.window.showQuickPick, 'function');
    assert.strictEqual(typeof vscode.window.showInputBox, 'function');
    assert.strictEqual(typeof vscode.window.registerCustomEditorProvider, 'function');
    assert.strictEqual(typeof vscode.workspace.getConfiguration, 'function');
    assert.strictEqual(typeof vscode.workspace._TextDocumentProxy, 'function');
    assert.strictEqual(typeof vscode.languages.registerCompletionItemProvider, 'function');
    assert.strictEqual(typeof vscode.languages.registerDocumentFormattingEditProvider, 'function');
    assert.strictEqual(typeof vscode.languages.registerCodeActionsProvider, 'function');
    assert.strictEqual(typeof vscode.languages.format, 'function');
    assert.strictEqual(typeof vscode.languages.codeAction, 'function');

    // Notebooks surface
    for (const sym of [
      'NotebookCellKind',
      'NotebookCellData',
      'NotebookData',
      'NotebookCellOutput',
      'NotebookCellOutputItem',
      'NotebookRange',
      'NotebookEdit',
      'NotebookController',
      'NotebookCellExecution',
    ]) {
      assert.ok(vscode[sym] !== undefined, `vscode.${sym} missing`);
    }
    for (const fn of [
      'registerNotebookSerializer',
      'createNotebookController',
      'createNotebookCellExecution',
      'onDidOpenNotebookDocument',
      'onDidCloseNotebookDocument',
      'onDidChangeNotebookDocument',
      'onDidSaveNotebookDocument',
      'onDidChangeActiveNotebookEditor',
    ]) {
      assert.strictEqual(typeof vscode.notebooks[fn], 'function', `vscode.notebooks.${fn} missing`);
    }

    // OutputChannel & Terminal surface
    const ch = vscode.window.createOutputChannel('SurfaceCheck');
    for (const m of ['append', 'appendLine', 'replace', 'clear', 'show', 'hide', 'dispose']) {
      assert.strictEqual(typeof ch[m], 'function', `OutputChannel.${m} missing`);
    }
    ch.dispose();
    const term = vscode.window.createTerminal('SurfaceTerm');
    for (const m of ['show', 'sendText', 'dispose']) {
      assert.strictEqual(typeof term[m], 'function', `Terminal.${m} missing`);
    }
    term.dispose();

    // SCM, Debug, Tasks, Tests, Authentication surface
    for (const sym of [
      'EventEmitter',
      'TreeItemCollapsibleState',
      'TreeItem',
      'ConfigurationTarget',
      'EndOfLine',
      'SourceControlInputBoxValidationType',
      'SourceControlInputBox',
      'SourceControlResourceGroup',
      'SourceControl',
      'DebugConsoleMode',
      'DebugConfigurationProviderTriggerKind',
      'Breakpoint',
      'SourceBreakpoint',
      'FunctionBreakpoint',
      'DebugAdapterExecutable',
      'DebugAdapterServer',
      'DebugAdapterNamedPipeServer',
      'DebugAdapterInlineImplementation',
      'TaskScope',
      'TaskRevealKind',
      'TaskPanelKind',
      'TaskGroup',
      'ProcessExecution',
      'ShellExecution',
      'CustomExecution',
      'Task',
      'TestRunProfileKind',
      'TestMessage',
      'TestTag',
      'TestRunRequest',
      'TestItem',
      'TestItemCollection',
      'TestRun',
      'TestRunProfile',
      'TestController',
    ]) {
      assert.ok(vscode[sym] !== undefined, `vscode.${sym} missing`);
    }
    assert.strictEqual(typeof vscode.scm.createSourceControl, 'function');
    assert.strictEqual(typeof vscode.scm.onDidChangeActiveSourceControl, 'function');
    for (const prop of [
      'activeDebugSession',
      'activeDebugConsole',
      'startDebugging',
      'stopDebugging',
      'registerDebugConfigurationProvider',
      'registerDebugAdapterDescriptorFactory',
      'registerDebugAdapterTrackerFactory',
      'addBreakpoints',
      'removeBreakpoints',
      'asDebugSourceUri',
      'onDidStartDebugSession',
      'onDidTerminateDebugSession',
      'onDidChangeActiveDebugSession',
      'onDidReceiveDebugSessionCustomEvent',
      'onDidChangeBreakpoints',
    ]) {
      assert.ok(prop in vscode.debug, `vscode.debug.${prop} missing`);
    }
    for (const prop of [
      'registerTaskProvider',
      'fetchTasks',
      'executeTask',
      'taskExecutions',
      'onDidStartTask',
      'onDidEndTask',
      'onDidStartTaskProcess',
      'onDidEndTaskProcess',
    ]) {
      assert.ok(prop in vscode.tasks, `vscode.tasks.${prop} missing`);
    }
    assert.strictEqual(typeof vscode.tests.createTestController, 'function');
    for (const fn of ['getSession', 'getAccounts', 'registerAuthenticationProvider', 'onDidChangeSessions']) {
      assert.strictEqual(typeof vscode.authentication[fn], 'function', `vscode.authentication.${fn} missing`);
    }

    // Env, extensions, rpc-bridge, and node-compat/fs surface
    assert.strictEqual(typeof vscode.env.refresh, 'function');
    assert.strictEqual(typeof vscode.extensions.onDidChange, 'function');
    assert.strictEqual(typeof vscode.extensions._setAll, 'function');
    assert.strictEqual(typeof vscode.extensions.getExtension, 'function');
    assert.strictEqual(typeof rpc.registerCommandHandler, 'function');
    assert.strictEqual(typeof rpc.unregisterCommandHandler, 'function');
    assert.strictEqual(typeof rpc.handleIncomingRequest, 'function');
    assert.strictEqual(typeof nodeFs.promises.readFile, 'function');
    assert.strictEqual(typeof nodeFs.promises.stat, 'function');
  });
});

describe('node-compat shims', () => {
  test('events EventEmitter delivers events', () => {
    const ee = new EventEmitter();
    let emitted = false;
    ee.on('testEvent', (val) => {
      emitted = val;
    });
    ee.emit('testEvent', true);
    assert.strictEqual(emitted, true);
  });

  test('path shim win32/posix flavors and differential parity against Node built-in path', () => {
    const expectedSep = process.platform === 'win32' ? '\\' : '/';
    const expectedDelimiter = process.platform === 'win32' ? ';' : ':';
    assert.strictEqual(compatPath.sep, expectedSep);
    assert.strictEqual(compatPath.delimiter, expectedDelimiter);
    assert.strictEqual(compatPath.join('a', 'b', 'c.rs'), ['a', 'b', 'c.rs'].join(compatPath.sep));
    assert.strictEqual(compatPath.posix.join('a', 'b', 'c.rs'), 'a/b/c.rs');
    assert.strictEqual(compatPath.win32.join('a', 'b', 'c.rs'), 'a\\b\\c.rs');
    assert.strictEqual(compatPath.basename('/a/b/c.rs'), 'c.rs');
    assert.strictEqual(compatPath.extname('/a/b/c.rs'), '.rs');

    assert.strictEqual(compatPath.win32.sep, '\\');
    assert.strictEqual(compatPath.win32.delimiter, ';');
    assert.strictEqual(compatPath.posix.sep, '/');
    assert.strictEqual(compatPath.posix.delimiter, ':');
    assert.strictEqual(compatPath.win32.basename('C:\\workspace\\src\\lib.rs'), 'lib.rs');
    assert.strictEqual(compatPath.win32.dirname('C:\\workspace\\src\\lib.rs'), 'C:\\workspace\\src');
    assert.strictEqual(compatPath.win32.dirname('C:\\lib.rs'), 'C:\\');
    assert.strictEqual(compatPath.win32.extname('C:\\workspace\\src\\lib.rs'), '.rs');
    assert.strictEqual(compatPath.win32.isAbsolute('C:\\workspace\\src\\lib.rs'), true);
    assert.strictEqual(compatPath.win32.isAbsolute('C:relative.rs'), false);
    assert.strictEqual(compatPath.win32.normalize('C:\\workspace\\src\\..\\lib.rs'), 'C:\\workspace\\lib.rs');
    assert.strictEqual(compatPath.win32.resolve('C:\\workspace\\src', '../lib.rs'), 'C:\\workspace\\lib.rs');
    assert.strictEqual(compatPath.win32.relative('C:\\workspace\\src', 'C:\\workspace\\tests\\a.rs'), '..\\tests\\a.rs');
    assert.strictEqual(compatPath.posix.dirname('/a/b/c.rs'), '/a/b');
    assert.strictEqual(compatPath.posix.isAbsolute('C:\\a'), false);
    assert.strictEqual(compatPath.posix.relative('/a/b', '/a/c/d.rs'), '../c/d.rs');
    const parsedPosix = compatPath.posix.parse('/a/b/file.txt');
    assert.strictEqual(parsedPosix.dir, '/a/b');
    assert.strictEqual(parsedPosix.name, 'file');
    assert.strictEqual(parsedPosix.ext, '.txt');
    assert.strictEqual(compatPath.posix.format(parsedPosix), '/a/b/file.txt');
    const parsedWin = compatPath.win32.parse('C:\\a\\b\\file.txt');
    assert.strictEqual(parsedWin.root, 'C:\\');
    assert.strictEqual(parsedWin.dir, 'C:\\a\\b');
    assert.strictEqual(parsedWin.base, 'file.txt');
    assert.strictEqual(compatPath.win32.format(parsedWin), 'C:\\a\\b\\file.txt');

    const diffCases = [
      ['win32', 'dirname', ['C:/']],
      ['win32', 'parse', ['C:/']],
      ['win32', 'format', [compatPath.win32.parse('C:/')]],
      ['win32', 'extname', ['C:..']],
      ['win32', 'parse', ['C:..']],
      ['win32', 'extname', ['.']],
      ['win32', 'extname', ['..']],
      ['win32', 'parse', ['.']],
      ['win32', 'parse', ['..']],
      ['win32', 'parse', ['.gitignore']],
      ['win32', 'format', [compatPath.win32.parse('.gitignore')]],
      ['win32', 'parse', ['./.gitignore']],
      ['win32', 'dirname', ['\\\\server\\share']],
      ['win32', 'basename', ['\\\\server\\share']],
      ['win32', 'basename', ['\\\\server\\share\\']],
      ['win32', 'parse', ['\\\\server\\share']],
      ['win32', 'format', [compatPath.win32.parse('\\\\server\\share')]],
      ['win32', 'dirname', ['//server/share/dir/file.txt']],
      ['win32', 'parse', ['//server/share/dir/file.txt']],
      ['win32', 'format', [compatPath.win32.parse('//server/share/dir/file.txt')]],
      ['win32', 'relative', ['\\\\server\\share1\\a', '\\\\server\\share2\\b']],
      ['win32', 'relative', ['\\\\server1\\share\\a', '\\\\server2\\share\\b']],
      ['posix', 'extname', ['.']],
      ['posix', 'extname', ['..']],
      ['posix', 'parse', ['.']],
      ['posix', 'parse', ['..']],
      ['posix', 'parse', ['.gitignore']],
      ['posix', 'format', [compatPath.posix.parse('.gitignore')]],
      ['posix', 'parse', ['./.gitignore']],
      ['posix', 'parse', ['./']],
      ['posix', 'dirname', ['/a/../b/']],
      ['posix', 'parse', ['/a/../b/']],
      ['posix', 'format', [compatPath.posix.parse('/a/../b/')]],
      ['posix', 'dirname', ['a//b/']],
    ];
    if (process.platform === 'win32') {
      diffCases.push(['win32', 'resolve', ['C:foo']]);
      diffCases.push(['win32', 'resolve', ['c:foo']]);
      diffCases.push(['win32', 'resolve', ['D:../foo']]);
    }
    for (const [flavor, method, args] of diffCases) {
      const actual = JSON.stringify(compatPath[flavor][method](...args));
      const expected = JSON.stringify(nodeBuiltinPath[flavor][method](...args));
      assert.strictEqual(
        actual,
        expected,
        `path.${flavor}.${method}(${JSON.stringify(args)}) mismatch`
      );
    }
  });

  test('fs shim mocked RPC, sync handlers, callbacks, encodings, and error propagation', async () => {
    await nodeFs.promises.stat('/tmp/nonexistent');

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
      assert.strictEqual(dirents.length, 3);
      assert.ok(dirents[0] instanceof nodeFs.Dirent);
      assert.strictEqual(dirents[0].name, 'dirA');
      assert.strictEqual(dirents[0].isDirectory(), true);
      assert.strictEqual(dirents[0].isFile(), false);
      assert.strictEqual(dirents[1].isFile(), true);
      assert.strictEqual(dirents[1].isDirectory(), false);
      assert.strictEqual(dirents[2].isSymbolicLink(), true);
      assert.strictEqual(dirents[2].isFile(), false);
      assert.strictEqual(dirents[2].isDirectory(), false);

      assert.strictEqual(await nodeFs.promises.mkdir('/tmp/first/second', { recursive: true }), '/tmp/first');
      assert.strictEqual(await nodeFs.promises.mkdir('/tmp/single'), undefined);

      await nodeFs.promises.writeFile('/enc/b64.txt', Buffer.from('hello').toString('base64'), 'base64');
      const lastWrite = fsRpcLog[fsRpcLog.length - 1];
      assert.ok(Array.isArray(lastWrite.params.data));
      assert.strictEqual(lastWrite.params.data.join(','), '104,101,108,108,111');

      assert.strictEqual(await nodeFs.promises.readFile('/enc/b64.txt', 'base64'), Buffer.from('hello').toString('base64'));
      assert.strictEqual(await nodeFs.promises.readFile('/enc/b64.txt', { encoding: 'hex' }), '68656c6c6f');
      const bufRead = await nodeFs.promises.readFile('/enc/b64.txt', null);
      assert.ok(bufRead instanceof Uint8Array && bufRead.length === 5);

      await assert.rejects(() => nodeFs.promises.readFile('/missing'), (e) => e.code === 'ENOENT');

      assert.strictEqual(await nodeFs.promises.access('/a', nodeFs.constants.R_OK), undefined);
      assert.strictEqual(await nodeFs.promises.rm('/a', { recursive: true, force: true }), undefined);
      assert.strictEqual(await nodeFs.promises.rename('/a', '/b'), undefined);
      assert.strictEqual(await nodeFs.promises.copyFile('/a', '/b', nodeFs.constants.COPYFILE_EXCL), undefined);

      await new Promise((resolve, reject) => {
        nodeFs.writeFile('/cb/test.txt', '6869', 'hex', (err) => {
          if (err) return reject(err);
          const w = fsRpcLog[fsRpcLog.length - 1];
          assert.ok(Array.isArray(w.params.data) && w.params.data[0] === 0x68 && w.params.data[1] === 0x69);
          resolve();
        });
      });

      rpc.setSyncHandler((method, params) => {
        if (method === 'fs.stat') {
          return params.path === '/exists'
            ? { size: 4, isFile: true, isDirectory: false, isSymbolicLink: false }
            : { error: { code: 'ENOENT', message: 'missing' } };
        }
        if (method === 'fs.readFile') return 'sync-ok';
        if (method === 'fs.mkdir') return { created: true, path: params.path, firstCreated: '/sync-first' };
        if (method === 'fs.readdir') return [{ name: 's.txt', isFile: true, isDirectory: false, isSymbolicLink: false }];
        return { ok: true };
      });
      assert.strictEqual(nodeFs.existsSync('/exists'), true);
      assert.strictEqual(nodeFs.existsSync('/nope'), false);
      assert.strictEqual(nodeFs.readFileSync('/exists', 'utf8'), 'sync-ok');
      assert.strictEqual(nodeFs.mkdirSync('/sync-first/a', { recursive: true }), '/sync-first');
      assert.strictEqual(nodeFs.readdirSync('/d', { withFileTypes: true })[0].isFile(), true);
      assert.strictEqual(nodeFs.statSync('/exists').size, 4);
      nodeFs.writeFileSync('/w', 'abc', 'utf8');
      nodeFs.accessSync('/exists', nodeFs.constants.F_OK);
      nodeFs.copyFileSync('/a', '/b', nodeFs.constants.COPYFILE_EXCL);
      nodeFs.renameSync('/a', '/b');
      nodeFs.rmSync('/b', { recursive: true });
      nodeFs.unlinkSync('/c');

      // Callback safety: omitted/non-function callbacks must not throw
      nodeFs.readFile('/exists', 'utf8');
      nodeFs.readFile('/missing', 'utf8', null);
      nodeFs.writeFile('/w', 'abc', 'utf8');
      nodeFs.writeFile('/w', 'abc', undefined, 'not-a-fn');
    } finally {
      rpc.setSyncHandler(null);
      rpc.call = savedCall;
    }
  });

  test('buffer shim encodings, slice/subarray, BE/LE, bounds, NaN validation, and UTF-8 maximal subpart', () => {
    const bufMod = loadNodeCompat('buffer');
    const CompatBuffer = bufMod.Buffer || bufMod;
    assert.strictEqual(typeof bufMod.SlowBuffer, 'function');
    assert.ok(typeof bufMod.kMaxLength === 'number' && bufMod.kMaxLength > 0);
    assert.strictEqual(bufMod.INSPECT_MAX_BYTES, 50);
    assert.strictEqual(bufMod.constants.MAX_LENGTH, bufMod.kMaxLength);

    const utf8 = CompatBuffer.from('café 🚀', 'utf8');
    assert.strictEqual(CompatBuffer.isBuffer(utf8), true);
    assert.strictEqual(CompatBuffer.isBuffer(new Uint8Array(4)), false);
    assert.strictEqual(utf8.toString('utf8'), 'café 🚀');
    assert.strictEqual(String(utf8), 'café 🚀');
    assert.strictEqual(CompatBuffer.byteLength('café 🚀', 'utf8'), utf8.length);

    assert.ok(CompatBuffer.isEncoding('utf8') && CompatBuffer.isEncoding('UTF-8'));
    assert.ok(CompatBuffer.isEncoding('base64url') && CompatBuffer.isEncoding('ucs2'));
    assert.ok(!CompatBuffer.isEncoding('unknown-enc'));

    const hexBuf = CompatBuffer.from('deadbeef', 'hex');
    assert.strictEqual(hexBuf.readUInt32BE(0), 0xdeadbeef);
    assert.strictEqual(hexBuf.readUInt32LE(0), 0xefbeadde);
    assert.strictEqual(hexBuf.toString('hex'), 'deadbeef');
    assert.strictEqual(hexBuf.toString('base64'), '3q2+7w==');
    assert.strictEqual(hexBuf.toString('base64url'), '3q2-7w');
    assert.strictEqual(CompatBuffer.from('3q2-7w', 'base64url').toString('hex'), 'deadbeef');
    assert.strictEqual(CompatBuffer.from('hi', 'utf16le').toString('ucs2'), 'hi');
    assert.strictEqual(CompatBuffer.from('ABC', 'ascii').toString('latin1'), 'ABC');

    const a = CompatBuffer.alloc(2, 0x41);
    const b = CompatBuffer.from('BC');
    const c = CompatBuffer.concat([a, b]);
    assert.strictEqual(c.toString('utf8'), 'AABC');
    assert.strictEqual(c.indexOf('AB'), 1);
    assert.strictEqual(c.includes('BC'), true);

    const sliceView = c.slice(1, 3);
    assert.ok(CompatBuffer.isBuffer(sliceView));
    sliceView[0] = 0x5a; // 'Z'
    assert.strictEqual(c.toString('utf8'), 'AZBC');

    const subView = c.subarray(2, 4);
    assert.ok(CompatBuffer.isBuffer(subView));
    assert.strictEqual(subView.toString('utf8'), 'BC');

    const wBuf = CompatBuffer.alloc(16);
    assert.strictEqual(wBuf.write('hello', 2, 5, 'utf8'), 5);
    assert.strictEqual(wBuf.toString('utf8', 2, 7), 'hello');
    wBuf.writeInt16BE(-1234, 8);
    assert.strictEqual(wBuf.readInt16BE(8), -1234);
    wBuf.writeInt32LE(-0x123456, 10);
    assert.strictEqual(wBuf.readInt32LE(10), -0x123456);

    const copyDest = CompatBuffer.alloc(4);
    assert.strictEqual(CompatBuffer.from('abcdef').copy(copyDest, 0, 1, 5), 4);
    assert.ok(copyDest.equals(CompatBuffer.from('bcde')));
    assert.ok(CompatBuffer.compare(CompatBuffer.from('a'), CompatBuffer.from('b')) < 0);
    assert.ok(CompatBuffer.isBuffer(bufMod.SlowBuffer(4)));

    assert.throws(() => CompatBuffer.alloc(-1), RangeError);
    assert.throws(() => CompatBuffer.from([1, 2]).readUInt32BE(0), RangeError);

    for (const [args, label] of [
      [['a', NaN], 'write NaN offset'],
      [['a', 0, NaN], 'write NaN length'],
      [['a', Infinity], 'write Infinity offset'],
      [['a', 1.5], 'write fractional offset'],
      [['a', 0, 1.5], 'write fractional length'],
      [['a', -1], 'write negative offset'],
      [['a', 5], 'write >length offset'],
    ]) {
      assert.throws(() => CompatBuffer.alloc(4).write(...args), RangeError, label);
    }
    assert.throws(() => CompatBuffer.alloc(4).write('a', null), TypeError);

    const emojiBytes = CompatBuffer.from('😀');
    assert.strictEqual(emojiBytes.toString('utf8', 0, 2), '\ufffd');
    assert.strictEqual(emojiBytes.toString('utf8', 0, 3), '\ufffd');
    assert.strictEqual(CompatBuffer.from([0xf0, 0x80]).toString('utf8'), '\ufffd\ufffd');
    assert.strictEqual(CompatBuffer.from([0xf0, 0x9f, 0x41]).toString('utf8'), '\ufffdA');

    const uBuf1 = CompatBuffer.alloc(5);
    assert.strictEqual(uBuf1.write('hello', undefined, 'utf8'), 5);
    assert.strictEqual(uBuf1.toString('utf8'), 'hello');
    const uBuf2 = CompatBuffer.alloc(5);
    assert.strictEqual(uBuf2.write('hello', undefined, 3), 5);
    assert.strictEqual(uBuf2.toString('utf8'), 'hello');
  });

  test('url shim URL, URLSearchParams, parse/format/resolve, fileURLToPath, pathToFileURL, punycode, and bare drive URLs', () => {
    const compatUrl = loadNodeCompat('url');
    const u = new compatUrl.URL('https://example.com:8443/docs/index.html?q=rust#top');
    assert.strictEqual(u.hostname, 'example.com');
    assert.strictEqual(u.port, '8443');
    assert.strictEqual(u.pathname, '/docs/index.html');
    assert.strictEqual(u.searchParams.get('q'), 'rust');
    assert.strictEqual(u.hash, '#top');
    u.searchParams.append('lang', 'js');
    assert.strictEqual(u.search, '?q=rust&lang=js');
    assert.strictEqual(compatUrl.URL.canParse('https://example.com'), true);
    assert.strictEqual(compatUrl.URL.canParse('not a url'), false);

    assert.throws(() => new compatUrl.URL('not a valid url'), TypeError);

    const parsed = compatUrl.parse('https://example.com/a?x=1&y=2&x=3', true);
    assert.deepStrictEqual(parsed.query.x, ['1', '3']);
    assert.strictEqual(parsed.query.y, '2');
    assert.strictEqual(compatUrl.resolve('https://example.com/a/b', '../c'), 'https://example.com/c');
    assert.strictEqual(compatUrl.format(u), u.href);

    const winFileUrl = compatUrl.pathToFileURL('C:\\my dir\\100%#?.rs', { windows: true });
    assert.strictEqual(winFileUrl.href, 'file:///C:/my%20dir/100%25%23%3F.rs');
    assert.strictEqual(compatUrl.fileURLToPath(winFileUrl, { windows: true }), 'C:\\my dir\\100%#?.rs');

    const uncUrl = compatUrl.pathToFileURL('\\\\fileserver\\share\\app\\main.rs', { windows: true });
    assert.strictEqual(uncUrl.href, 'file://fileserver/share/app/main.rs');
    assert.strictEqual(compatUrl.fileURLToPath(uncUrl, { windows: true }), '\\\\fileserver\\share\\app\\main.rs');

    const posixUrl = compatUrl.pathToFileURL('/tmp/hello world.txt', { windows: false });
    assert.strictEqual(posixUrl.href, 'file:///tmp/hello%20world.txt');
    assert.strictEqual(compatUrl.fileURLToPath(posixUrl, { windows: false }), '/tmp/hello world.txt');

    assert.throws(() => compatUrl.fileURLToPath('https://example.com/a'), TypeError);

    assert.strictEqual(compatUrl.domainToASCII('münchen.de'), 'xn--mnchen-3ya.de');
    assert.strictEqual(compatUrl.domainToUnicode('xn--mnchen-3ya.de'), 'münchen.de');

    const bareDriveUrl = new compatUrl.URL('file:///C:');
    assert.strictEqual(bareDriveUrl.href, 'file:///C:');
    assert.strictEqual(bareDriveUrl.pathname, '/C:');
    assert.strictEqual(compatUrl.fileURLToPath('file:///C:', { windows: true }), 'C:');
    assert.strictEqual(compatUrl.fileURLToPath('file:///C:/', { windows: true }), 'C:\\');
  });

  test('util shim format, inspect, promisify, callbackify, inherits, isDeepStrictEqual, TextEncoder/Decoder, and types', async () => {
    const compatUtil = loadNodeCompat('util');
    assert.strictEqual(compatUtil.format('%s=%d %%', 'port', 8080), 'port=8080 %');
    assert.match(compatUtil.inspect({ a: 1, b: [2, 3] }), /a:\s*1/);

    const cyclic = { name: 'root' };
    cyclic.self = cyclic;
    assert.ok(compatUtil.inspect(cyclic).includes('[Circular'));
    const jsonCirc = compatUtil.format('%j', cyclic);
    assert.ok(typeof jsonCirc === 'string' && jsonCirc.includes('[Circular]'));

    const asyncAdd = compatUtil.promisify((x, y, cb) => cb(null, x + y));
    assert.strictEqual(await asyncAdd(20, 22), 42);
    const asyncFail = compatUtil.promisify((cb) => cb(new Error('promisify-boom')));
    await assert.rejects(() => asyncFail(), { message: 'promisify-boom' });

    const cbInc = compatUtil.callbackify(async (x) => x + 1);
    const cbVal = await new Promise((resolve, reject) => {
      cbInc(9, (err, v) => (err ? reject(err) : resolve(v)));
    });
    assert.strictEqual(cbVal, 10);

    function Base() {}
    Base.prototype.ping = () => 'pong';
    function Sub() {}
    compatUtil.inherits(Sub, Base);
    assert.strictEqual(new Sub().ping(), 'pong');
    assert.strictEqual(Sub.super_, Base);

    assert.strictEqual(compatUtil.isDeepStrictEqual({ a: [1, NaN], b: new Map([['k', 2]]) }, { a: [1, NaN], b: new Map([['k', 2]]) }), true);
    assert.strictEqual(compatUtil.isDeepStrictEqual(+0, -0), false);
    assert.strictEqual(compatUtil.isDeepStrictEqual({ a: 1 }, { a: '1' }), false);

    assert.strictEqual(compatUtil.types.isUint8Array(new Uint8Array(2)), true);
    assert.strictEqual(compatUtil.types.isDate(new Date()), true);
    assert.strictEqual(compatUtil.types.isRegExp(/abc/), true);
    assert.strictEqual(compatUtil.types.isPromise(Promise.resolve()), true);
    assert.strictEqual(compatUtil.types.isMap(new Map()), true);
    assert.strictEqual(compatUtil.types.isSet(new Set()), true);
    assert.strictEqual(compatUtil.types.isNativeError(new TypeError('x')), true);

    const enc = new compatUtil.TextEncoder();
    const dec = new compatUtil.TextDecoder();
    assert.strictEqual(dec.decode(enc.encode('rustcode 🚀')), 'rustcode 🚀');
    assert.strictEqual(dec.decode(Uint8Array.from([0xf0, 0x9f])), '\ufffd');
    assert.strictEqual(dec.decode(Uint8Array.from([0xf0, 0x9f, 0x98])), '\ufffd');
    assert.strictEqual(dec.decode(Uint8Array.from([0xe2, 0x82])), '\ufffd');
    assert.strictEqual(dec.decode(Uint8Array.from([0xf0, 0x80])), '\ufffd\ufffd');

    const c1 = {}; c1.self = c1;
    const c2 = {}; c2.self = c2;
    const c3 = {}; c3.self = c3;
    const c4 = { self: {} }; c4.self.self = c4.self;
    assert.strictEqual(compatUtil.isDeepStrictEqual(c1, c2), true);
    assert.strictEqual(compatUtil.isDeepStrictEqual(c3, c4), false);
    assert.strictEqual(compatUtil.isDeepStrictEqual(c4, c3), false);
    const shared = { n: 1 };
    assert.strictEqual(compatUtil.isDeepStrictEqual({ p: shared, q: shared }, { p: { n: 1 }, q: { n: 1 } }), true);

    assert.strictEqual(compatUtil.isDeepStrictEqual(new Date(NaN), new Date(NaN)), false);
    const re1 = /abc/g;
    const re2 = /abc/g;
    re1.lastIndex = 2;
    assert.strictEqual(compatUtil.isDeepStrictEqual(re1, re2), false);
    const d1 = new Date(1000); d1.tag = 1;
    const d2 = new Date(1000); d2.tag = 2;
    assert.strictEqual(compatUtil.isDeepStrictEqual(d1, d2), false);
  });

  test('os shim env.getOsInfo RPC hydration and fallback', () => {
    const osPath = require.resolve(nodeBuiltinPath.join(EXT_HOST_JS_DIR, 'node-compat', 'os.js'));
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
      const compatOs = require(osPath);
      assert.strictEqual(compatOs.platform(), 'linux');
      assert.strictEqual(compatOs.arch(), 'arm64');
      assert.strictEqual(compatOs.homedir(), '/home/rustcode');
      assert.strictEqual(compatOs.tmpdir(), '/tmp/rustcode');
      assert.strictEqual(compatOs.hostname(), 'rustcode-box');
      assert.strictEqual(compatOs.release(), '6.8.0-rustcode');
      assert.strictEqual(compatOs.EOL, '\n');
      assert.strictEqual(compatOs.cpus().length, 1);
      assert.strictEqual(compatOs.cpus()[0].model, 'Mock ARM');
      assert.strictEqual(compatOs.totalmem(), 16 * 1024 * 1024 * 1024);
      assert.strictEqual(compatOs.uptime(), 1234);
      assert.ok(compatOs.constants && compatOs.constants.signals && compatOs.constants.errno);

      delete require.cache[osPath];
      rpc.setSyncHandler(null);
      const fallbackOs = require(osPath);
      assert.ok(typeof fallbackOs.homedir() === 'string' && fallbackOs.homedir().length > 0);
      assert.ok(typeof fallbackOs.tmpdir() === 'string' && fallbackOs.tmpdir().length > 0);
      assert.ok(fallbackOs.endianness() === 'LE' || fallbackOs.endianness() === 'BE');
      assert.ok(Array.isArray(fallbackOs.cpus()) && fallbackOs.cpus().length >= 1);
    } finally {
      rpc.setSyncHandler(null);
      rpc.callSync = savedSync;
      delete require.cache[osPath];
    }
  });

  test('crypto shim NIST hashes, streaming copy, HMAC, PBKDF2, random, and timingSafeEqual', () => {
    const compatCrypto = loadNodeCompat('crypto');
    assert.strictEqual(
      compatCrypto.createHash('sha256').update('abc').digest('hex'),
      'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
    );
    assert.strictEqual(
      compatCrypto.createHash('sha224').update('abc').digest('hex'),
      '23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7'
    );
    assert.strictEqual(
      compatCrypto.createHash('sha1').update('abc').digest('hex'),
      'a9993e364706816aba3e25717850c26c9cd0d89d'
    );
    assert.strictEqual(
      compatCrypto.createHash('md5').update('abc').digest('hex'),
      '900150983cd24fb0d6963f7d28e17f72'
    );
    assert.strictEqual(
      compatCrypto.createHash('sha384').update('abc').digest('hex'),
      'cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7'
    );
    assert.strictEqual(
      compatCrypto.createHash('sha512').update('abc').digest('hex'),
      'ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f'
    );

    const hStream = compatCrypto.createHash('sha256').update('a').update('b');
    const hClone = hStream.copy();
    assert.strictEqual(hStream.update('c').digest('hex'), 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
    assert.strictEqual(hClone.update('d').digest().length, 32);

    assert.strictEqual(
      compatCrypto.createHmac('sha256', 'key').update('The quick brown fox jumps over the lazy dog').digest('hex'),
      'f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8'
    );
    assert.strictEqual(
      compatCrypto.pbkdf2Sync('password', 'salt', 1, 20, 'sha1').toString('hex'),
      '0c60c80f961f0e71f3a9b524af6012062fe037a6'
    );

    assert.match(compatCrypto.randomUUID(), /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i);
    assert.strictEqual(compatCrypto.randomBytes(16).length, 16);
    const rInt = compatCrypto.randomInt(10, 20);
    assert.ok(rInt >= 10 && rInt < 20);
    assert.strictEqual(compatCrypto.timingSafeEqual(Uint8Array.from([1, 2]), Uint8Array.from([1, 2])), true);
    assert.strictEqual(compatCrypto.timingSafeEqual(Uint8Array.from([1, 2]), Uint8Array.from([1, 3])), false);
    assert.ok(compatCrypto.getHashes().includes('sha256') && compatCrypto.getHashes().includes('sha512'));

    assert.throws(() => compatCrypto.createHash('md2-unsupported'), /not supported/i);
    assert.throws(() => compatCrypto.timingSafeEqual(Uint8Array.from([1]), Uint8Array.from([1, 2])), RangeError);
  });

  test('child_process shim spawn, exec, execFile, spawnSync, execSync, and live stdio ENOSYS', async () => {
    const cp = loadNodeCompat('child_process');
    const compatUtil = loadNodeCompat('util');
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
      assert.strictEqual(syncRes.status, 0);
      assert.strictEqual(syncRes.stdout, 'sync-out');
      assert.strictEqual(cp.spawnSync('false').status, 1);
      assert.strictEqual(cp.execSync('echo hi', { encoding: 'utf8' }), 'exec-sync-ok');

      const execAsync = compatUtil.promisify(cp.exec);
      const execPromOut = await execAsync('echo ok');
      assert.strictEqual(execPromOut.stdout, 'exec:echo ok');

      const execErr = await new Promise((resolve) => {
        cp.exec('fail-cmd', (err) => resolve(err));
      });
      assert.ok(execErr instanceof Error && execErr.code === 2);

      const efOut = await new Promise((resolve, reject) => {
        cp.execFile('node', ['-v'], (err, stdout) => (err ? reject(err) : resolve(stdout)));
      });
      assert.strictEqual(efOut, 'spawn-out\n');

      const child = cp.spawn('node', ['-e', 'console.log(1)']);
      const outChunks = [];
      const errChunks = [];
      child.stdout.on('data', (d) => outChunks.push(String(d)));
      child.stderr.on('data', (d) => errChunks.push(String(d)));
      const closeCode = await new Promise((resolve) => child.on('close', (code) => resolve(code)));
      assert.strictEqual(closeCode, 0);
      assert.strictEqual(child.pid, 42);
      assert.strictEqual(outChunks.join(''), 'spawn-out\n');
      assert.strictEqual(errChunks.join(''), 'warn\n');
      assert.strictEqual(child.kill('SIGTERM'), true);
      assert.strictEqual(child.killed, true);

      const spawnErr = await new Promise((resolve) => {
        const badChild = cp.spawn('missing-bin');
        badChild.on('error', (err) => resolve(err));
      });
      assert.ok(spawnErr instanceof Error && spawnErr.code === 'ENOENT');

      // Live stdio mode without sync handler must throw ENOSYS for spawnSync / execSync
      rpc.setSyncHandler(null);
      const clientIn = new PassThrough();
      const clientOut = new PassThrough();
      rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
      try {
        assert.throws(() => cp.spawnSync('node', ['-v']), (e) => e.code === 'ENOSYS');
        assert.throws(() => cp.execSync('echo hi'), (e) => e.code === 'ENOSYS');
      } finally {
        rpc.stopStdioTransport();
      }
    } finally {
      rpc.setSyncHandler(null);
      rpc.call = savedCallCp;
    }
  });
});
