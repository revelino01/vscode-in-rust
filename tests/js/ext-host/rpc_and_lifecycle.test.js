'use strict';

const { describe, test, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { PassThrough } = require('stream');

const { EXT_HOST_JS_DIR, REPO_ROOT } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));
const nodeFs = require(path.join(EXT_HOST_JS_DIR, 'node-compat', 'fs.js'));
const envMod = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'env.js'));

afterEach(() => {
  rpc.setSyncHandler(null);
  rpc.stopStdioTransport();
});

describe('rpc-bridge stdio transport and singleton invariants', () => {
  test('live stdio transport content-length and newline-json framing, chunked UTF-8, ENOSYS, and error rejection', async () => {
    for (const wireFormat of ['content-length', 'newline-json']) {
      const clientIn = new PassThrough();
      const clientOut = new PassThrough();
      const hostChunks = [];
      clientOut.on('data', (chunk) => hostChunks.push(chunk));

      rpc.startStdioTransport({ input: clientIn, output: clientOut, format: wireFormat, redirectConsole: false });
      try {
        assert.strictEqual(rpc.isLiveStdioMode(), true);
        assert.strictEqual(nodeFs.existsSync('/any'), false);
        assert.throws(() => nodeFs.readFileSync('/any'), (e) => e.code === 'ENOSYS');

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

        await new Promise((r) => setTimeout(r, 20));
        const rawOut = Buffer.concat(hostChunks).toString('utf8');
        assert.ok(rawOut.includes('"pong":true') && rawOut.includes('こんにちは 🚀'));

        const callPromise = rpc.call('fs.readFile', { path: 'missing.txt' });
        await new Promise((r) => setTimeout(r, 10));
        const allOut = Buffer.concat(hostChunks).toString('utf8');
        const idxReq = allOut.indexOf('"fs.readFile"');
        assert.notStrictEqual(idxReq, -1);
        const reqMatch = allOut.slice(Math.max(0, idxReq - 40), idxReq + 40).match(/"id":(\d+)/);
        assert.ok(reqMatch);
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
        await assert.rejects(() => callPromise, (e) => e.code === 'ENOENT');
      } finally {
        rpc.stopStdioTransport();
        assert.strictEqual(rpc.isLiveStdioMode(), false);
      }
    }
  });

  test('live framed stdio wire-format serializes Location.uri as string and returns executeCommand result', async () => {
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
        assert.ok(doc.uri instanceof vscode.Uri && pos instanceof vscode.Position && typeof token.onCancellationRequested === 'function');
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
      assert.ok(!defResp.error && Array.isArray(defResp.result));
      assert.strictEqual(defResp.result[0].uri, 'file:///wire/target.rs');
      assert.strictEqual(defResp.result[0].range.start.line, 3);

      sendToJs({
        type: 'request',
        id: 902,
        method: 'commands.executeCommand',
        params: { command: 'wire.echoSum', args: [19, 23] },
      });
      const cmdResp = await waitForResponse(902);
      assert.ok(!cmdResp.error);
      assert.strictEqual(cmdResp.result.sum, 42);
    } finally {
      defDisp.dispose();
      cmdDisp.dispose();
      rpc.stopStdioTransport();
    }
  });

  test('stdio transport handles EPIPE and destroyed output cleanly with ERR_RPC_CLOSED', async () => {
    const in1 = new PassThrough();
    const out1 = new PassThrough();
    rpc.startStdioTransport({ input: in1, output: out1, format: 'content-length', redirectConsole: false });
    const pending = rpc.call('window.getActiveTextEditor', {}, { timeoutMs: 2000 });
    const epipeErr = Object.assign(new Error('write EPIPE'), { code: 'EPIPE' });
    out1.emit('error', epipeErr);
    await assert.rejects(() => pending, (err) => err && err.code === 'ERR_RPC_CLOSED');
    assert.strictEqual(rpc.isLiveStdioMode(), false);

    const in2 = new PassThrough();
    const out2 = new PassThrough();
    rpc.startStdioTransport({ input: in2, output: out2, format: 'content-length', redirectConsole: false });
    out2.destroy();
    await assert.rejects(
      () => rpc.call('workspace.isTrusted', {}, { timeoutMs: 2000 }),
      (err) => err && err.code === 'ERR_RPC_CLOSED'
    );
    assert.strictEqual(rpc.isLiveStdioMode(), false);
  });

  test('globalThis singleton sharing across module reloads and Windows drive-case require', () => {
    const bridgeResolved = require.resolve(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));
    const clientIn = new PassThrough();
    const clientOut = new PassThrough();
    rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
    try {
      const savedCacheEntry = require.cache[bridgeResolved];
      delete require.cache[bridgeResolved];
      const rpcAlt = require(bridgeResolved);
      try {
        assert.strictEqual(rpcAlt.isLiveStdioMode(), true);
        rpc.registerCommandHandler('singleton.cmd', (v) => v + 1);
        assert.strictEqual(rpcAlt.hasCommandHandler('singleton.cmd'), true);

        if (process.platform === 'win32') {
          const lowerDrivePath = bridgeResolved.replace(/^[A-Za-z]:/, (m) => m.toLowerCase());
          const upperDrivePath = bridgeResolved.replace(/^[A-Za-z]:/, (m) => m.toUpperCase());
          const rpcLower = require(lowerDrivePath);
          const rpcUpper = require(upperDrivePath);
          assert.strictEqual(rpcLower.isLiveStdioMode(), true);
          assert.strictEqual(rpcUpper.isLiveStdioMode(), true);
          assert.strictEqual(rpcLower.hasCommandHandler('singleton.cmd'), true);
          assert.strictEqual(rpcUpper.hasCommandHandler('singleton.cmd'), true);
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
  });

  test('fire-and-forget calls across namespaces and notebooks/tasks produce 0 unhandledRejections on transport stop', async () => {
    let unhandledCount = 0;
    const onUnhandled = () => { unhandledCount++; };
    process.on('unhandledRejection', onUnhandled);
    try {
      const clientIn = new PassThrough();
      const clientOut = new PassThrough();
      rpc.startStdioTransport({ input: clientIn, output: clientOut, format: 'content-length', redirectConsole: false });
      try {
        const cmdDisp = vscode.commands.registerCommand('m12.localOnly', (x) => `local:${x}`);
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
      assert.strictEqual(unhandledCount, 0);

      // Notebooks & tasks shutdown storm
      const inStorm = new PassThrough();
      const outStorm = new PassThrough();
      const outFrames = [];
      outStorm.on('data', (chunk) => outFrames.push(chunk));
      rpc.startStdioTransport({ input: inStorm, output: outStorm, format: 'content-length', redirectConsole: false });
      try {
        const nbCtrl = vscode.notebooks.createNotebookController('storm-ctrl', 'jupyter-notebook', 'Storm');
        const nbExec = nbCtrl.createNotebookCellExecution({ index: 0, notebookUri: 'file:///storm.ipynb' });
        const nbDoc = { uri: vscode.Uri.parse('file:///storm.ipynb') };
        const out = new vscode.NotebookCellOutput([vscode.NotebookCellOutputItem.text('hi')]);

        const taskPromise = vscode.tasks.executeTask(new vscode.Task({ type: 'shell' }, vscode.TaskScope.Workspace, 't', 's'));
        await new Promise((r) => setImmediate(r));
        const written = Buffer.concat(outFrames).toString('utf8');
        const idMatch = written.match(/"id":(\d+)[^}]*"tasks\.executeTask"|"tasks\.executeTask"[^}]*"id":(\d+)/);
        const reqId = idMatch ? Number(idMatch[1] || idMatch[2]) : 1;
        const ackMsg = JSON.stringify({ type: 'response', id: reqId, result: { started: true } });
        const ackFrame = `Content-Length: ${Buffer.byteLength(ackMsg, 'utf8')}\r\n\r\n${ackMsg}`;
        inStorm.write(ackFrame);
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
        assert.strictEqual(unhandledCount, 0);
        nbCtrl.dispose();
      } finally {
        rpc.stopStdioTransport();
      }
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  });
});

describe('env, extensions, Memento, EnvVarCollection, ESM activation, deactivate, and l10n', () => {
  test('extHost.ping, module resolution diagnostics, env clipboard/openExternal/asExternalUri/logLevel, and Memento/EnvVarCollection', async () => {
    assert.strictEqual(vscode.version, '1.100.0');
    const pong = await rpc.handleIncomingRequest('extHost.ping', {});
    assert.strictEqual(pong.pong, true);
    assert.strictEqual(typeof pong.memory.rssBytes, 'number');

    rpc.installVscodeModuleHook();
    const diag = rpc.getModuleResolutionDiagnostics();
    assert.strictEqual(diag.hookInstalled, true);
    assert.strictEqual(diag.esmHookInstalled, true);
    assert.strictEqual(diag.mode, 'native-node');
    assert.strictEqual(diag.nativeBuiltinsAvailable, true);

    await vscode.env.clipboard.writeText('clip-m1');
    await vscode.env.clipboard.readText();
    await vscode.env.openExternal(vscode.Uri.parse('https://rustcode.dev'));
    await vscode.env.openExternal('https://rustcode.dev/docs');
    assert.strictEqual(await vscode.env.openExternal(null), false);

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
    assert.ok(foundExt && foundExt.id === 'RustCode.sample' && foundExt.extensionUri.fsPath === '/ext/sample');

    const savedCall = rpc.call;
    const capturedRpcs = [];
    rpc.call = async (method, params) => {
      capturedRpcs.push({ method, params });
      if (method === 'env.asExternalUri') return 'https://forwarded.local/port/3000';
      if (method === 'storage.getState') return params.scope === 'global' ? { hydratedKey: 'from-sqlite' } : { wsKey: 7 };
      if (method === 'storage.updateState') return { saved: true };
      return null;
    };
    try {
      const extUri = await vscode.env.asExternalUri(vscode.Uri.parse('http://localhost:3000'));
      assert.ok(extUri instanceof vscode.Uri && extUri.toString() === 'https://forwarded.local/port/3000');

      let logLv = null;
      const llDisp = vscode.env.onDidChangeLogLevel((lv) => { logLv = lv; });
      rpc.dispatchNotification('env.onDidChangeLogLevel', { logLevel: vscode.LogLevel.Debug });
      assert.strictEqual(vscode.env.logLevel, vscode.LogLevel.Debug);
      assert.strictEqual(logLv, vscode.LogLevel.Debug);
      llDisp.dispose();

      // Memento & EnvironmentVariableCollection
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
      assert.strictEqual(ctx.globalState.get('initG'), 'hello');
      assert.strictEqual(ctx.workspaceState.get('initW'), 99);
      assert.strictEqual(ctx.globalState.get('missing', 'def'), 'def');
      await ctx.globalState.update('theme', 'monokai');
      assert.strictEqual(ctx.globalState.get('theme'), 'monokai');
      assert.ok(ctx.globalState.keys().includes('theme'));
      assert.ok(capturedRpcs.some((r) => r.method === 'storage.updateState' && r.params.scope === 'global' && r.params.key === 'theme' && r.params.value === 'monokai'));
      await ctx.globalState.update('theme', undefined);
      assert.ok(!ctx.globalState.keys().includes('theme'));
      assert.ok(capturedRpcs.some((r) => r.method === 'storage.updateState' && r.params.delete === true));
      ctx.globalState.setKeysForSync(['initG']);
      assert.ok(capturedRpcs.some((r) => r.method === 'storage.setKeysForSync' && r.params.keys[0] === 'initG'));

      assert.ok(ctx.globalStorageUri instanceof vscode.Uri && ctx.globalStorageUri.fsPath.endsWith('pub.my-ext'));
      assert.ok(ctx.storageUri instanceof vscode.Uri && ctx.logUri instanceof vscode.Uri);

      ctx.environmentVariableCollection.persistent = false;
      ctx.environmentVariableCollection.description = 'My Toolchain';
      ctx.environmentVariableCollection.replace('FOO', '1');
      ctx.environmentVariableCollection.append('PATH', ':/opt/bin');
      ctx.environmentVariableCollection.prepend('PATH', '/pre/bin:');
      assert.strictEqual(ctx.environmentVariableCollection.get('FOO').value, '1');
      const scopedEnv = ctx.environmentVariableCollection.getScoped({ workspaceFolder: { uri: vscode.Uri.file('/ws/a') } });
      scopedEnv.replace('WS_VAR', 'yes');
      assert.strictEqual(scopedEnv.get('WS_VAR').value, 'yes');
      assert.ok(capturedRpcs.some((r) => r.method === 'env.updateEnvironmentVariables' && r.params.scope === 'file:///ws/a'));
      ctx.environmentVariableCollection.delete('FOO');
      assert.strictEqual(ctx.environmentVariableCollection.get('FOO'), undefined);
      ctx.environmentVariableCollection.clear();
      assert.strictEqual(Array.from(ctx.environmentVariableCollection).length, 0);
    } finally {
      rpc.call = savedCall;
    }
  });

  test('env.refresh, extensions.activate, onDidChange export preservation, and sample hello-world host activation', async () => {
    const savedCall = rpc.call;
    const tempExtDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode_ext_js_'));
    try {
      fs.writeFileSync(
        path.join(tempExtDir, 'ext.js'),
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
      assert.strictEqual(vscode.env.appRoot, tempExtDir);
      assert.strictEqual(vscode.env.shell, '/bin/bash');
      assert.strictEqual(vscode.env.uriScheme, 'rustcode');

      vscode.extensions._setAll([
        {
          id: 'RustCode.temp-js-ext',
          extensionPath: tempExtDir,
          isActive: false,
          packageJSON: { name: 'temp-js-ext', publisher: 'RustCode', main: './ext.js' },
          extensionKind: 1,
        },
      ]);
      assert.ok(vscode.extensions.getExtension('rustcode.temp-js-ext') !== undefined);
      const byShort = vscode.extensions.getExtension('TEMP-JS-EXT');
      assert.ok(byShort !== undefined && byShort.id === 'RustCode.temp-js-ext');

      const exportsObj = await byShort.activate();
      assert.strictEqual(exportsObj.ok, true);
      assert.strictEqual(exportsObj.hasUiKind, true);
      assert.strictEqual(byShort.isActive, true);

      rpc.dispatchNotification('extensions.onDidChange', [
        {
          id: 'RustCode.temp-js-ext',
          extensionPath: tempExtDir,
          isActive: true,
          packageJSON: { name: 'temp-js-ext', publisher: 'RustCode', main: './ext.js' },
          extensionKind: 1,
        },
      ]);
      assert.strictEqual(vscode.extensions.getExtension('rustcode.temp-js-ext').exports.ok, true);

      const helloPath = path.join(REPO_ROOT, 'resources', 'sample-extensions', 'hello-world');
      const helloPkg = JSON.parse(fs.readFileSync(path.join(helloPath, 'package.json'), 'utf8'));
      const actHostRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'rustcode.sample-hello-world',
        extensionPath: helloPath,
        packageJSON: helloPkg,
      });
      assert.strictEqual(actHostRes.activated, true);
      assert.strictEqual(rpc.hasCommandHandler('sample.helloWorld'), true);
    } finally {
      rpc.call = savedCall;
      fs.rmSync(tempExtDir, { recursive: true, force: true });
    }
  });

  test('ESM activation (type:module, .mjs, extensionless, directory), deactivate timeout, late rejection guard, shutdown, and l10n', async () => {
    rpc.installVscodeModuleHook();
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-esm-'));
    try {
      // 1. ESM extension via "type": "module" in package.json
      const esmPkgDir = path.join(tmpRoot, 'esm-pkg');
      fs.mkdirSync(esmPkgDir, { recursive: true });
      fs.writeFileSync(
        path.join(esmPkgDir, 'package.json'),
        JSON.stringify({ name: 'esm-pkg', version: '1.0.0', type: 'module', main: './index.js' })
      );
      fs.writeFileSync(
        path.join(esmPkgDir, 'index.js'),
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
      const mjsDir = path.join(tmpRoot, 'mjs-ext');
      fs.mkdirSync(mjsDir, { recursive: true });
      fs.writeFileSync(
        path.join(mjsDir, 'ext.mjs'),
        [
          "import vscode, { Position } from 'vscode';",
          "export function activate() {",
          "  return { mjsOk: true, pos: new Position(2, 3), ver: vscode.version };",
          "}",
          "export function deactivate() {",
          "  return new Promise(() => {});",
          "}",
        ].join('\n')
      );

      const actRes1 = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.esm-pkg',
        extensionPath: esmPkgDir,
        packageJSON: { name: 'esm-pkg', type: 'module', main: './index.js' },
      });
      assert.strictEqual(actRes1.activated, true);
      const esmExt = vscode.extensions.getExtension('test.esm-pkg');
      assert.strictEqual(esmExt.isActive, true);
      assert.strictEqual(esmExt.exports.sameUriCtor, true);
      assert.strictEqual(esmExt.exports.hasComments, true);
      assert.ok(
        esmExt.exports.storageUriIsUri &&
        esmExt.exports.globalStorageUriIsUri &&
        esmExt.exports.logUriIsUri &&
        esmExt.exports.extensionUriIsUri
      );
      assert.ok(
        !esmExt.exports.storagePath.startsWith(esmPkgDir) &&
        !esmExt.exports.globalStoragePath.startsWith(esmPkgDir) &&
        !esmExt.exports.logPath.startsWith(esmPkgDir)
      );
      assert.strictEqual(await vscode.commands.executeCommand('esmPkg.ping', 'ok'), 'pong:ok:1.100.0');

      const deactRes1 = await rpc.handleIncomingRequest('extensions.deactivate', {
        id: 'test.esm-pkg',
        reason: 'disable',
        timeoutMs: 1000,
      });
      assert.strictEqual(deactRes1.deactivated, true);
      assert.strictEqual(deactRes1.hadDeactivate, true);
      assert.strictEqual(deactRes1.timedOut, false);
      assert.strictEqual(esmExt.isActive, false);
      assert.strictEqual(rpc.hasCommandHandler('esmPkg.ping'), false);

      const actRes2 = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.mjs-ext',
        extensionPath: mjsDir,
        packageJSON: { name: 'mjs-ext', main: './ext.mjs' },
      });
      assert.strictEqual(actRes2.activated, true);
      const mjsExt = vscode.extensions.getExtension('test.mjs-ext');
      assert.strictEqual(mjsExt.exports.mjsOk, true);
      assert.strictEqual(mjsExt.exports.pos.line, 2);

      const shutdownRes = await rpc.handleIncomingRequest('extHost.shutdown', { timeoutMs: 60 });
      assert.ok(shutdownRes.count >= 1);
      const mjsDeact = shutdownRes.deactivated.find((d) => d.id === 'test.mjs-ext');
      assert.strictEqual(mjsDeact.timedOut, true);

      // Extensionless ESM main, directory main, and extensionless .mjs main
      const extlessEsmDir = path.join(tmpRoot, 'extless-esm');
      fs.mkdirSync(path.join(extlessEsmDir, 'out'), { recursive: true });
      fs.writeFileSync(
        path.join(extlessEsmDir, 'package.json'),
        JSON.stringify({ name: 'extless-esm', version: '1.0.0', type: 'module', main: './out/extension' })
      );
      fs.writeFileSync(
        path.join(extlessEsmDir, 'out', 'extension.js'),
        "import { version } from 'vscode'; export function activate() { return { kind: 'extless-esm', version }; }\n"
      );
      const extlessRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.extless-esm',
        extensionPath: extlessEsmDir,
        packageJSON: { name: 'extless-esm', type: 'module', main: './out/extension' },
      });
      assert.strictEqual(extlessRes.activated, true);
      assert.strictEqual(vscode.extensions.getExtension('test.extless-esm').exports.kind, 'extless-esm');

      const dirMainEsmDir = path.join(tmpRoot, 'dirmain-esm');
      fs.mkdirSync(path.join(dirMainEsmDir, 'out'), { recursive: true });
      fs.writeFileSync(
        path.join(dirMainEsmDir, 'package.json'),
        JSON.stringify({ name: 'dirmain-esm', version: '1.0.0', type: 'module', main: './out' })
      );
      fs.writeFileSync(
        path.join(dirMainEsmDir, 'out', 'index.js'),
        "import { Uri } from 'vscode'; export function activate() { return { kind: 'dirmain-esm', isUri: Uri.file('/a') instanceof Uri }; }\n"
      );
      const dirMainRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.dirmain-esm',
        extensionPath: dirMainEsmDir,
        packageJSON: { name: 'dirmain-esm', type: 'module', main: './out' },
      });
      assert.strictEqual(dirMainRes.activated, true);
      assert.strictEqual(vscode.extensions.getExtension('test.dirmain-esm').exports.isUri, true);

      const extlessMjsDir = path.join(tmpRoot, 'extless-mjs');
      fs.mkdirSync(path.join(extlessMjsDir, 'out'), { recursive: true });
      fs.writeFileSync(
        path.join(extlessMjsDir, 'out', 'mod.mjs'),
        "import { Position } from 'vscode'; export function activate() { return { kind: 'extless-mjs', line: new Position(4, 1).line }; }\n"
      );
      const extlessMjsRes = await rpc.handleIncomingRequest('extensions.activate', {
        id: 'test.extless-mjs',
        extensionPath: extlessMjsDir,
        packageJSON: { name: 'extless-mjs', main: './out/mod' },
      });
      assert.strictEqual(extlessMjsRes.activated, true);
      assert.strictEqual(vscode.extensions.getExtension('test.extless-mjs').exports.line, 4);

      // Late rejection after deactivate() timeout must NOT cause unhandledRejection
      const lateRejectDir = path.join(tmpRoot, 'late-reject-ext');
      fs.mkdirSync(lateRejectDir, { recursive: true });
      fs.writeFileSync(
        path.join(lateRejectDir, 'index.js'),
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
      assert.strictEqual(lateAct.activated, true);
      const unhandledErrors = [];
      const onUnhandled = (reason) => { unhandledErrors.push(reason); };
      process.on('unhandledRejection', onUnhandled);
      try {
        const lateDeact = await rpc.handleIncomingRequest('extensions.deactivate', {
          id: 'test.late-reject-ext',
          reason: 'disable',
          timeoutMs: 20,
        });
        assert.strictEqual(lateDeact.deactivated, true);
        assert.strictEqual(lateDeact.timedOut, true);
        await new Promise((r) => setTimeout(r, 100));
        assert.strictEqual(unhandledErrors.length, 0);
      } finally {
        process.removeListener('unhandledRejection', onUnhandled);
      }

      await rpc.handleIncomingRequest('extHost.shutdown', { timeoutMs: 200 });

      // vscode.l10n bundle loading, Uri instance, positional/named/comment t()
      const bundlePath = path.join(tmpRoot, 'bundle.l10n.fr.json');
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
        assert.ok(vscode.l10n.uri instanceof vscode.Uri);
        assert.strictEqual(vscode.l10n.bundle['Hello {0}!'], 'Bonjour {0} !');
        assert.strictEqual(vscode.l10n.t('Hello {0}!', 'RustCode'), 'Bonjour RustCode !');
        assert.strictEqual(vscode.l10n.t('Open {file} ({count})', { file: 'a.rs', count: 3 }), 'Ouvrir a.rs (3)');
        assert.strictEqual(vscode.l10n.t({ message: 'Save', comment: 'verb' }), 'Enregistrer');
        assert.strictEqual(vscode.l10n.t({ message: 'Save', comment: ['noun'] }), 'Sauvegarde');
        assert.strictEqual(vscode.l10n.t('Fallback {0}', 42), 'Fallback 42');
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
  });
});
