'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

describe('vscode.notebooks API', () => {
  test('notebook data types, serializer, controller execution, interruptExecution, and renderer messaging', async () => {
    assert.strictEqual(vscode.NotebookCellKind.Markup, 1);
    assert.strictEqual(vscode.NotebookCellKind.Code, 2);
    assert.strictEqual(typeof vscode.notebooks.registerNotebookSerializer, 'function');
    assert.strictEqual(typeof vscode.notebooks.createNotebookController, 'function');
    assert.strictEqual(typeof vscode.notebooks.createNotebookCellExecution, 'function');
    assert.strictEqual(typeof vscode.notebooks.onDidOpenNotebookDocument, 'function');

    const nbCell = new vscode.NotebookCellData(vscode.NotebookCellKind.Code, 'x = 1', 'python');
    const nbData = new vscode.NotebookData([nbCell]);
    assert.strictEqual(nbData.cells.length, 1);

    const outItem = vscode.NotebookCellOutputItem.text('hello');
    const outItemJson = outItem.toJSON();
    assert.strictEqual(outItemJson.mime, 'text/plain');
    assert.ok(Array.isArray(outItemJson.data) && outItemJson.data.length === 5);
    const cellOutput = new vscode.NotebookCellOutput([outItem]);
    assert.strictEqual(cellOutput.items.length, 1);

    const nbRange = new vscode.NotebookRange(0, 2);
    assert.ok(!nbRange.isEmpty);
    const nbEdit = vscode.NotebookEdit.replaceCells(nbRange, [nbCell]);
    assert.strictEqual(nbEdit.newCells.length, 1);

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

    try {
      const deser = await rpc.handleIncomingRequest('notebooks.deserializeNotebook', {
        notebookType: 'jupyter-notebook',
        content: 'abc',
      });
      assert.strictEqual(deser.cells.length, 1);
      assert.strictEqual(deser.cells[0].value, '3');

      const ser = await rpc.handleIncomingRequest('notebooks.serializeNotebook', {
        notebookType: 'jupyter-notebook',
        data: deser,
      });
      assert.ok(Array.isArray(ser) && ser[0] === 1);

      await rpc.handleIncomingRequest('notebooks.executeCells', {
        controllerId: 'pure-rust',
        cells: [nbCell],
        cellIndices: [3],
        notebook: { uri: 'file:///demo.ipynb' },
      });
      assert.strictEqual(executedCount, 1);
      assert.strictEqual(executedCells[0].index, 3);
      assert.strictEqual(executedCells[0].notebookUri, 'file:///demo.ipynb');
      assert.strictEqual(executedCells[0].document.getText(), 'x = 1');

      let interrupted = '';
      ctrl.interruptHandler = (notebook) => {
        interrupted = notebook.uri;
      };
      await rpc.handleIncomingRequest('notebooks.interruptExecution', {
        controllerId: 'pure-rust',
        notebook: { uri: 'file:///demo.ipynb' },
      });
      assert.strictEqual(interrupted, 'file:///demo.ipynb');
    } finally {
      ctrl.dispose();
      serDisp.dispose();
    }

    // Renderer messaging
    const savedCall = rpc.call;
    const captured = [];
    rpc.call = async (method, params) => {
      captured.push({ method, params });
      return null;
    };
    try {
      const rm = vscode.notebooks.createRendererMessaging('my.renderer');
      let rmGot = null;
      const rmSub = rm.onDidReceiveMessage((m) => { rmGot = m; });
      await rm.postMessage({ hello: 'renderer' });
      rpc.dispatchNotification('notebooks.onDidReceiveRendererMessage.my.renderer', { reply: 1 });
      assert.ok(rmGot && rmGot.reply === 1);
      assert.ok(captured.some((r) => r.method === 'notebooks.postRendererMessage'));
      rmSub.dispose();
    } finally {
      rpc.call = savedCall;
    }
  });
});

describe('vscode.comments API', () => {
  test('createCommentController, commentingRangeProvider, CommentThread, CommentReply, and provideCommentingRanges RPC', async () => {
    rpc.dispatchNotification('workspace.onDidOpenTextDocument', {
      uri: 'file:///proj/demo.ts',
      fileName: '/proj/demo.ts',
      languageId: 'typescript',
      version: 1,
      text: 'const x = 1;\nconst y = 2;\n',
    });

    const commentCtrl = vscode.comments.createCommentController('pr-review', 'PR Review');
    commentCtrl.commentingRangeProvider = {
      provideCommentingRanges(doc, tok) {
        assert.ok(doc.uri instanceof vscode.Uri && tok && typeof tok.onCancellationRequested === 'function');
        return [new vscode.Range(0, 0, 2, 0)];
      },
    };
    const thread = commentCtrl.createCommentThread(vscode.Uri.file('/proj/demo.ts'), new vscode.Range(0, 0, 0, 5), [
      { body: new vscode.MarkdownString('Looks good!'), mode: vscode.CommentMode.Preview, author: { name: 'Alice' } },
    ]);
    thread.collapsibleState = vscode.CommentThreadCollapsibleState.Expanded;
    thread.state = vscode.CommentThreadState.Resolved;
    const reply = new vscode.CommentReply('Thanks!', thread);
    assert.strictEqual(reply.text, 'Thanks!');
    assert.strictEqual(reply.thread, thread);

    const commentRanges = await rpc.handleIncomingRequest('comments.provideCommentingRanges', {
      controllerId: 'pr-review',
      uri: 'file:///proj/demo.ts',
    });
    assert.ok(Array.isArray(commentRanges) && commentRanges.length === 1);
    thread.dispose();
    commentCtrl.dispose();
  });
});

describe('vscode.authentication API', () => {
  test('registerAuthenticationProvider RPC handlers, cross-type provider isolation, and getSession options', async () => {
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
    try {
      const gotSessions = await rpc.handleIncomingRequest('authentication.getSessions', {
        providerId: 'github',
        scopes: ['read'],
      });
      assert.ok(Array.isArray(gotSessions) && gotSessions.length === 1);
      const createdSession = await rpc.handleIncomingRequest('authentication.createSession', {
        providerId: 'github',
        scopes: ['repo'],
      });
      assert.strictEqual(createdSession.id, 'sess_2');
      const removedSession = await rpc.handleIncomingRequest('authentication.removeSession', {
        providerId: 'github',
        sessionId: 'sess_2',
      });
      assert.strictEqual(removedSession, true);

      await assert.rejects(
        () => rpc.invokeProvider('SourceControl', 'github', 'provideOriginalResource'),
        /Provider not found: SourceControl:github/
      );
    } finally {
      authDisp.dispose();
    }

    const authProvDisp = vscode.authentication.registerAuthenticationProvider('oauth-test', 'OAuth', {
      getSessions: () => [],
      createSession: (scopes) => ({ id: 's_created', accessToken: 'tok', account: { id: 'u1', label: 'dev' }, scopes }),
      removeSession: () => {},
    });
    try {
      const silentNone = await vscode.authentication.getSession('oauth-test', ['read'], { silent: true });
      assert.strictEqual(silentNone, undefined);
      const createdSess = await vscode.authentication.getSession('oauth-test', ['read'], { createIfNone: true });
      assert.ok(createdSess && createdSess.id === 's_created');
    } finally {
      authProvDisp.dispose();
    }
  });
});
