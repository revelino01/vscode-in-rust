'use strict';

const { describe, test, afterEach } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const {
  EXT_HOST_JS_DIR,
  REPO_ROOT,
  extHostDir,
  loadExtHost,
  loadExtension,
  repoRoot,
  restoreRequireHook,
} = require('./helpers');

const RPC_BRIDGE_PATH = path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js');
const ACTIVE_CHILDREN = new Set();

process.on('exit', () => {
  for (const child of ACTIVE_CHILDREN) {
    if (child.exitCode === null && child.signalCode === null) {
      try {
        child.kill('SIGKILL');
      } catch (_) {}
    }
  }
});

afterEach(() => {
  restoreRequireHook();
});

function encodeFrame(obj) {
  const body = Buffer.from(JSON.stringify(obj), 'utf8');
  const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, 'ascii');
  return Buffer.concat([header, body]);
}

function spawnExtHostClient() {
  const child = spawn(process.execPath, [RPC_BRIDGE_PATH], {
    cwd: REPO_ROOT,
    env: { ...process.env, RUSTCODE_RPC_FORMAT: 'content-length' },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  ACTIVE_CHILDREN.add(child);

  let buf = Buffer.alloc(0);
  let nextReqId = 1;
  const pending = new Map();
  const outboundRequests = [];
  const notifications = [];
  let onHostRequest = null;

  child.once('exit', (code, signal) => {
    ACTIVE_CHILDREN.delete(child);
    for (const { reject, timer } of pending.values()) {
      clearTimeout(timer);
      reject(new Error(`Extension host exited early (code=${code}, signal=${signal})`));
    }
    pending.clear();
  });

  child.stdout.on('data', (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    while (true) {
      const headerEnd = buf.indexOf('\r\n\r\n');
      if (headerEnd === -1) break;
      const header = buf.slice(0, headerEnd).toString('ascii');
      const m = /content-length:\s*(\d+)/i.exec(header);
      if (!m) {
        buf = buf.slice(headerEnd + 4);
        continue;
      }
      const len = parseInt(m[1], 10);
      const bodyStart = headerEnd + 4;
      if (buf.length < bodyStart + len) break;
      const raw = buf.slice(bodyStart, bodyStart + len).toString('utf8');
      buf = buf.slice(bodyStart + len);
      const msg = JSON.parse(raw);

      if (msg.type === 'response' && pending.has(msg.id)) {
        const { resolve, reject, timer } = pending.get(msg.id);
        clearTimeout(timer);
        pending.delete(msg.id);
        if (msg.error) reject(new Error(typeof msg.error === 'string' ? msg.error : msg.error.message));
        else resolve(msg.result);
      } else if (msg.type === 'request') {
        outboundRequests.push(msg);
        Promise.resolve(onHostRequest ? onHostRequest(msg.method, msg.params || {}) : null)
          .then((result) => {
            if (!child.killed && child.stdin.writable) {
              child.stdin.write(encodeFrame({ type: 'response', id: msg.id, result }));
            }
          })
          .catch((err) => {
            if (!child.killed && child.stdin.writable) {
              child.stdin.write(encodeFrame({ type: 'response', id: msg.id, error: err.message }));
            }
          });
      } else if (msg.type === 'notification') {
        notifications.push(msg);
      }
    }
  });

  function sendRequest(method, params = {}, timeoutMs = 5000) {
    const id = nextReqId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (pending.delete(id)) {
          reject(new Error(`RPC request '${method}' timed out after ${timeoutMs}ms`));
        }
      }, timeoutMs);
      if (typeof timer.unref === 'function') timer.unref();
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(encodeFrame({ type: 'request', id, method, params }));
    });
  }

  function sendNotification(channel, data) {
    child.stdin.write(encodeFrame({ type: 'notification', channel, data }));
  }

  function close() {
    return new Promise((resolve) => {
      if (child.exitCode !== null || child.signalCode !== null) {
        ACTIVE_CHILDREN.delete(child);
        return resolve(child.exitCode);
      }
      let settled = false;
      const finish = (code) => {
        if (settled) return;
        settled = true;
        clearTimeout(killTimer);
        clearTimeout(giveUpTimer);
        ACTIVE_CHILDREN.delete(child);
        resolve(code);
      };
      child.once('exit', (code) => finish(code));
      try {
        child.stdin.end();
      } catch (_) {}
      const killTimer = setTimeout(() => {
        if (child.exitCode === null && child.signalCode === null) {
          try {
            child.kill('SIGKILL');
          } catch (_) {}
        }
      }, 800);
      if (typeof killTimer.unref === 'function') killTimer.unref();
      const giveUpTimer = setTimeout(() => finish(child.exitCode), 2500);
      if (typeof giveUpTimer.unref === 'function') giveUpTimer.unref();
    });
  }

  return {
    child,
    outboundRequests,
    notifications,
    setHostHandler(fn) {
      onHostRequest = fn;
    },
    sendRequest,
    sendNotification,
    close,
  };
}

describe('extension host cross-feature workflows', () => {
  test('node-compat url + path + fs sandbox URI-to-path roundtrip and readdir withFileTypes', async () => {
    const hostRoot = extHostDir();
    const files = new Map();
    const { rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'fs.writeFile') {
          files.set(params.path, Buffer.isBuffer(params.data) ? params.data.toString('utf8') : String(params.data));
          return { written: true };
        }
        if (method === 'fs.readFile') {
          if (!files.has(params.path)) {
            return { error: { code: 'ENOENT', message: `ENOENT: ${params.path}` } };
          }
          return files.get(params.path);
        }
        if (method === 'fs.readdir') {
          if (params.withFileTypes || (params.options && params.options.withFileTypes)) {
            return [
              { name: 'alpha.txt', isFile: true, isDirectory: false, isSymbolicLink: false },
              { name: 'sub', isFile: false, isDirectory: true, isSymbolicLink: false },
            ];
          }
          return ['alpha.txt', 'sub'];
        }
        return null;
      },
    });

    try {
      const urlMod = require(path.join(hostRoot, 'node-compat', 'url.js'));
      const pathMod = require(path.join(hostRoot, 'node-compat', 'path.js'));
      const fsCompat = require(path.join(hostRoot, 'node-compat', 'fs.js'));
      const samplePath = process.platform === 'win32'
        ? 'C:\\workspace\\proj\\alpha.txt'
        : '/workspace/proj/alpha.txt';
      const fileUrl = urlMod.pathToFileURL(samplePath);
      assert.ok(fileUrl.href.startsWith('file:///'), `Expected file:/// URL, got ${fileUrl.href}`);
      const roundtripPath = urlMod.fileURLToPath(fileUrl);
      const joined = pathMod.join(pathMod.dirname(roundtripPath), 'alpha.txt');

      await fsCompat.promises.writeFile(joined, 'cross-feature-content', 'utf8');
      const content = await fsCompat.promises.readFile(joined, 'utf8');
      assert.strictEqual(content, 'cross-feature-content');

      const dirents = await fsCompat.promises.readdir(pathMod.dirname(joined), { withFileTypes: true });
      assert.strictEqual(dirents.length, 2);
      assert.strictEqual(typeof dirents[0].isFile, 'function');
      assert.strictEqual(dirents[0].isFile(), true);
      assert.strictEqual(dirents[1].isDirectory(), true);
    } finally {
      void rpc;
      restore();
    }
  });

  test('commands + window + rpc-bridge structured error propagation', async () => {
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'commands.registerCommand') return { registered: true, command: params.command };
        if (method === 'commands.executeCommand') {
          if (params.command === 'missing.cmd') {
            return { error: { code: 'ENOENT', message: 'Command not found: missing.cmd' } };
          }
          return { ok: true, command: params.command };
        }
        if (method === 'window.showInformationMessage') return 'Confirmed';
        return null;
      },
    });

    try {
      const disp = vscode.commands.registerCommand('e2e.greet', async (name) => {
        const choice = await vscode.window.showInformationMessage(`Hi ${name}`, 'Confirmed');
        return `greeted:${name}:${choice}`;
      });

      const out = await rpc.handleIncomingRequest('commands.executeCommand', {
        command: 'e2e.greet',
        args: ['RustCode'],
      });
      assert.strictEqual(out, 'greeted:RustCode:Confirmed');

      await assert.rejects(
        () => vscode.commands.executeCommand('missing.cmd'),
        (err) => err && err.code === 'ENOENT' && /Command not found/.test(err.message)
      );
      disp.dispose();
    } finally {
      restore();
    }
  });

  test('node-compat buffer + crypto + os + child_process over RPC', async () => {
    const hostRoot = extHostDir();
    const { restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'env.getOsInfo') {
          return {
            platform: process.platform,
            arch: process.arch,
            type: process.platform === 'win32' ? 'Windows_NT' : 'Linux',
            release: '6.0.0',
            homedir: os.homedir(),
            tmpdir: os.tmpdir(),
            hostname: 'rustcode-host',
            eol: process.platform === 'win32' ? '\r\n' : '\n',
          };
        }
        if (method === 'process.exec') {
          return {
            pid: 4242,
            exitCode: 0,
            signal: null,
            stdout: `exec:${params.command}${process.platform === 'win32' ? '\r\n' : '\n'}`,
            stderr: '',
          };
        }
        return null;
      },
    });

    try {
      const BufferMod = require(path.join(hostRoot, 'node-compat', 'buffer.js'));
      const cryptoMod = require(path.join(hostRoot, 'node-compat', 'crypto.js'));
      const osMod = require(path.join(hostRoot, 'node-compat', 'os.js'));
      const cpMod = require(path.join(hostRoot, 'node-compat', 'child_process.js'));
      const BufferCtor = BufferMod.Buffer || BufferMod;

      const buf = BufferCtor.from('abc', 'utf8');
      const hex = cryptoMod.createHash('sha256').update(buf).digest('hex');
      assert.strictEqual(hex, 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');

      const expectedEol = process.platform === 'win32' ? '\r\n' : '\n';
      assert.strictEqual(osMod.EOL, expectedEol);

      const execResult = await new Promise((resolve, reject) => {
        const child = cpMod.exec('echo ok', (err, stdout, stderr) => {
          if (err) reject(err);
          else resolve({ stdout, stderr, child });
        });
        assert.ok(child, 'exec must return a ChildProcess instance');
      });
      assert.ok(execResult.stdout.includes('exec:echo ok'));
    } finally {
      restore();
    }
  });

  test('workspace hydration + config update + affectsConfiguration + showTextDocument', async () => {
    const rpcLog = [];
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        rpcLog.push({ method, params });
        if (method === 'extensions.getAll') return [];
        if (method === 'workspace.getWorkspaceFolders') {
          return [{ uri: 'file:///workspace/app', name: 'app', index: 0 }];
        }
        if (method === 'workspace.getConfiguration') {
          return params && params.section === 'editor'
            ? { minimap: { enabled: true }, tabSize: 4 }
            : { editor: { minimap: { enabled: true }, tabSize: 4 } };
        }
        if (method === 'workspace.updateConfiguration') {
          return Promise.resolve({ updated: true, key: params.key });
        }
        if (method === 'workspace.openTextDocument') {
          return Promise.resolve({
            uri: 'file:///workspace/app/main.rs',
            fileName: '/workspace/app/main.rs',
            languageId: 'rust',
            version: 1,
            isDirty: false,
            isUntitled: false,
            eol: 1,
            text: 'fn main() {}\n',
            lineCount: 2,
          });
        }
        if (method === 'window.showTextDocument') {
          return Promise.resolve({
            document: {
              uri: 'file:///workspace/app/main.rs',
              fileName: '/workspace/app/main.rs',
              languageId: 'rust',
              version: 1,
              text: 'fn main() {}\n',
            },
            selection: { start: { line: 0, character: 0 }, end: { line: 0, character: 0 } },
            selections: [{ start: { line: 0, character: 0 }, end: { line: 0, character: 0 } }],
            viewColumn: 1,
          });
        }
        return null;
      },
    });

    try {
      assert.ok(
        Array.isArray(vscode.workspace.workspaceFolders) && vscode.workspace.workspaceFolders.length === 1,
        'workspaceFolders must hydrate from workspace.getWorkspaceFolders RPC'
      );

      const cfg = vscode.workspace.getConfiguration('editor');
      assert.strictEqual(cfg.get('tabSize'), 4);
      await cfg.update('minimap.enabled', false, vscode.ConfigurationTarget.Workspace);

      let affectsMinimap = false;
      let affectsFont = true;
      const sub = vscode.workspace.onDidChangeConfiguration((e) => {
        affectsMinimap = e.affectsConfiguration('editor.minimap.enabled');
        affectsFont = e.affectsConfiguration('editor.fontSize');
      });
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', {
        affectedKeys: ['editor.minimap.enabled'],
      });
      assert.strictEqual(affectsMinimap, true, 'affectsConfiguration must return true for changed key');
      assert.strictEqual(affectsFont, false, 'affectsConfiguration must return false for unrelated key');
      sub.dispose();

      const doc = await vscode.workspace.openTextDocument(vscode.Uri.parse('file:///workspace/app/main.rs'));
      assert.strictEqual(doc.languageId, 'rust');
      assert.strictEqual(typeof doc.offsetAt, 'function');
      assert.strictEqual(typeof doc.positionAt, 'function');

      const editor = await vscode.window.showTextDocument(doc, 1);
      assert.ok(editor && editor.document, 'window.showTextDocument must return TextEditorProxy');
      assert.ok(vscode.window.activeTextEditor, 'window.activeTextEditor must be populated');
    } finally {
      restore();
    }
  });

  test('env clipboard + openExternal + extensions.activate + onDidChange', async () => {
    let clipStore = '';
    const opened = [];
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') {
          return [{ id: 'rustcode.demo', name: 'demo', publisher: 'rustcode', version: '1.0.0', isActive: false }];
        }
        if (method === 'env.getEnvironment') {
          return {
            appName: 'RustCode',
            appRoot: process.platform === 'win32' ? 'C:\\RustCode' : '/opt/rustcode',
            shell: process.platform === 'win32' ? 'cmd.exe' : '/bin/bash',
            uriScheme: 'rustcode',
            language: 'en',
          };
        }
        if (method === 'env.clipboardWrite') {
          clipStore = params.value;
          return Promise.resolve({ written: true });
        }
        if (method === 'env.clipboardRead') {
          return Promise.resolve(clipStore);
        }
        if (method === 'env.openExternal') {
          opened.push(params.uri);
          return Promise.resolve(true);
        }
        if (method === 'extensions.activate') {
          return Promise.resolve({ activated: true, id: params.id, exports: { ready: true } });
        }
        return null;
      },
    });

    try {
      await vscode.env.clipboard.writeText('copied-from-ext');
      const read = await vscode.env.clipboard.readText();
      assert.strictEqual(read, 'copied-from-ext');
      assert.strictEqual(await vscode.env.openExternal(vscode.Uri.parse('https://example.org')), true);
      assert.strictEqual(await vscode.env.openExternal(''), false);
      assert.deepStrictEqual(opened, ['https://example.org/']);

      assert.strictEqual(vscode.env.uriScheme, 'rustcode');
      assert.notStrictEqual(vscode.env.appRoot, '/rustcode');

      let changedCount = 0;
      vscode.extensions.onDidChange(() => {
        changedCount++;
      });
      const ext = vscode.extensions.getExtension('rustcode.demo');
      assert.ok(ext, 'getExtension must find hydrated extension');
      await ext.activate();
      rpc.dispatchNotification('extensions.onDidChange', {});
      assert.ok(changedCount >= 1);
    } finally {
      restore();
    }
  });

  test('TreeDataProvider + onDidChangeTreeData + TreeItem.command dispatch', async () => {
    const notifications = [];
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        notifications.push({ method, params });
        if (method === 'commands.executeCommand') return { ran: params.command };
        return { ok: true };
      },
    });

    try {
      const emitter = new vscode.EventEmitter();
      const provider = {
        onDidChangeTreeData: emitter.event,
        getTreeItem: (el) => el,
        getChildren: (el) => {
          if (!el) {
            return [
              {
                label: 'src',
                collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
                command: { title: 'Open', command: 'outline.select', arguments: ['src'] },
              },
            ];
          }
          return [{ label: 'main.rs', collapsibleState: vscode.TreeItemCollapsibleState.None }];
        },
      };

      const disp = vscode.window.registerTreeDataProvider('projectOutlineView', provider);
      const items = await rpc.handleIncomingRequest('treeView.getChildren', {
        providerId: 'projectOutlineView',
        element: null,
      });
      assert.strictEqual(items.length, 1);
      assert.ok(items[0].id, 'Normalized TreeItem must have stable fallback id');
      assert.strictEqual(items[0].command.command, 'outline.select');

      const children = await rpc.handleIncomingRequest('treeView.getChildren', {
        providerId: 'projectOutlineView',
        element: items[0].id,
      });
      assert.strictEqual(children.length, 1);
      assert.strictEqual(children[0].label, 'main.rs');

      emitter.fire(undefined);
      assert.ok(
        notifications.some((n) => n.method === 'treeView.onDidChangeTreeData'),
        'Firing onDidChangeTreeData must notify Rust host'
      );

      const cmdRes = await vscode.commands.executeCommand(items[0].command.command, ...items[0].command.arguments);
      assert.deepStrictEqual(cmdRes, { ran: 'outline.select' });
      disp.dispose();
    } finally {
      restore();
    }
  });

  test('tests.createTestController + runTests + failure message + window warning', async () => {
    const calls = [];
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        calls.push({ method, params });
        return { ok: true };
      },
    });

    try {
      const ctrl = vscode.tests.createTestController('js-suite', 'JS Suite');
      const item = ctrl.createTestItem('t_fail', 'failing case', vscode.Uri.file('/tmp/spec.test.js'));
      ctrl.items.replace([item]);

      ctrl.createRunProfile('Run', vscode.TestRunProfileKind.Run, async (request) => {
        const run = ctrl.createTestRun(request, 'JS Run', true);
        run.failed(item, new vscode.TestMessage('Assertion failed: 1 !== 2'), 12);
        run.appendOutput('FAIL t_fail\r\n');
        run.end();
        await vscode.window.showWarningMessage('1 test failed', 'Rerun');
      }, true);

      await rpc.handleIncomingRequest('tests.runTests', {
        controllerId: 'js-suite',
        request: { include: ['t_fail'] },
      });

      assert.ok(calls.some((c) => c.method === 'tests.updateTestState' && c.params.state === 'failed'));
      assert.ok(calls.some((c) => c.method === 'tests.endTestRun'));
      assert.ok(calls.some((c) => c.method === 'window.showWarningMessage'));
      ctrl.dispose();
    } finally {
      restore();
    }
  });

  test('util.promisify + fs callback ENOENT + path OS-aware sep/delimiter', async () => {
    const hostRoot = extHostDir();
    const { restore } = loadExtHost({
      mockRpc: (method) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'fs.readFile') {
          return { error: { code: 'ENOENT', message: 'No such file' } };
        }
        return null;
      },
    });

    try {
      const utilMod = require(path.join(hostRoot, 'node-compat', 'util.js'));
      const pathMod = require(path.join(hostRoot, 'node-compat', 'path.js'));
      const fsCompat = require(path.join(hostRoot, 'node-compat', 'fs.js'));

      const expectedSep = process.platform === 'win32' ? '\\' : '/';
      const expectedDelim = process.platform === 'win32' ? ';' : ':';
      assert.strictEqual(pathMod.sep, expectedSep, 'node-compat/path.sep must match host OS');
      assert.strictEqual(pathMod.delimiter, expectedDelim, 'node-compat/path.delimiter must match host OS');

      const readFileAsync = utilMod.promisify(fsCompat.readFile);
      await assert.rejects(
        () => readFileAsync('missing.txt', 'utf8'),
        (err) => err && err.code === 'ENOENT'
      );

      const circular = { name: 'node' };
      circular.self = circular;
      const formatted = utilMod.format('obj=%j', circular);
      assert.ok(typeof formatted === 'string' && formatted.length > 0);
    } finally {
      restore();
    }
  });
});

describe('extension host end-to-end extension workflows', () => {
  test('load and run sample-extensions/hello-world end-to-end', async () => {
    const rpcCalls = [];
    const helloDir = path.join(repoRoot(), 'resources', 'sample-extensions', 'hello-world');

    const loaded = loadExtension(helloDir, {
      mockRpc: (method, params) => {
        rpcCalls.push({ method, params });
        if (method === 'extensions.getAll') {
          return [
            {
              id: 'rustcode.sample-hello-world',
              name: 'sample-hello-world',
              publisher: 'rustcode',
              version: '0.0.1',
              isActive: false,
            },
          ];
        }
        if (method === 'window.showInformationMessage') {
          return 'Acknowledge';
        }
        return { ok: true };
      },
    });

    try {
      assert.strictEqual(loaded.manifest.name, 'sample-hello-world');
      const context = { subscriptions: [] };
      loaded.exports.activate(context);
      assert.strictEqual(context.subscriptions.length, 1);

      await loaded.rpc.handleIncomingRequest('commands.executeCommand', {
        command: 'sample.helloWorld',
        args: [],
      });

      const msgCall = rpcCalls.find((c) => c.method === 'window.showInformationMessage');
      assert.ok(msgCall, 'sample.helloWorld must trigger window.showInformationMessage');
      assert.strictEqual(msgCall.params.message, 'Hello World from RustCode Extension Host!');

      loaded.exports.deactivate();
    } finally {
      loaded.restore();
    }
  });

  test('extension-driven TestController discovery, run, failure reporting, and rerun', async () => {
    const events = [];
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        events.push({ method, params });
        return { ok: true };
      },
    });

    try {
      const controller = vscode.tests.createTestController('e2e-runner', 'E2E Runner');
      const suiteItem = controller.createTestItem('suite', 'Math Suite', vscode.Uri.file('/repo/tests/math.rs'));
      const passItem = controller.createTestItem('pass_1', 'addition passes', vscode.Uri.file('/repo/tests/math.rs'));
      const failItem = controller.createTestItem('fail_1', 'division fails', vscode.Uri.file('/repo/tests/math.rs'));
      suiteItem.children.replace([passItem, failItem]);
      controller.items.replace([suiteItem]);

      controller.createRunProfile('Default', vscode.TestRunProfileKind.Run, (request) => {
        const run = controller.createTestRun(request, 'Automated Run', true);
        run.started(passItem);
        run.passed(passItem, 3);
        run.started(failItem);
        run.failed(failItem, new vscode.TestMessage('expected 2, got 3'), 11);
        run.appendOutput('1 passed, 1 failed\n');
        run.end();
      }, true);

      await rpc.handleIncomingRequest('tests.runTests', {
        controllerId: 'e2e-runner',
        request: { include: ['suite'] },
      });

      assert.ok(events.some((e) => e.method === 'tests.createController' && e.params.id === 'e2e-runner'));
      assert.ok(events.some((e) => e.method === 'tests.updateTestState' && e.params.testId === 'pass_1' && e.params.state === 'passed'));
      assert.ok(events.some((e) => e.method === 'tests.updateTestState' && e.params.testId === 'fail_1' && e.params.state === 'failed'));
      assert.ok(events.some((e) => e.method === 'tests.appendRunOutput'));
      assert.ok(events.some((e) => e.method === 'tests.endTestRun'));
      controller.dispose();
    } finally {
      restore();
    }
  });

  test('contributed TreeView outline provider with refresh and command click', async () => {
    const calls = [];
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        calls.push({ method, params });
        return { ok: true };
      },
    });

    try {
      let revision = 1;
      const emitter = new vscode.EventEmitter();
      const provider = {
        onDidChangeTreeData: emitter.event,
        getTreeItem: (el) => el,
        getChildren: (el) => {
          if (!el) {
            return [
              {
                id: 'root_src',
                label: `src (rev ${revision})`,
                collapsibleState: vscode.TreeItemCollapsibleState.Collapsed,
              },
            ];
          }
          return [
            {
              id: 'leaf_lib',
              label: 'lib.rs',
              collapsibleState: vscode.TreeItemCollapsibleState.None,
              command: { title: 'Refresh', command: 'projectOutline.refresh', arguments: [revision] },
            },
          ];
        },
      };

      const disp = vscode.window.registerTreeDataProvider('projectOutlineView', provider);
      const rootNodes = await rpc.handleIncomingRequest('treeView.getChildren', {
        providerId: 'projectOutlineView',
        element: null,
      });
      assert.strictEqual(rootNodes[0].label, 'src (rev 1)');

      const childNodes = await rpc.handleIncomingRequest('treeView.getChildren', {
        providerId: 'projectOutlineView',
        element: 'root_src',
      });
      assert.strictEqual(childNodes[0].label, 'lib.rs');

      let refreshedArg = null;
      const cmdDisp = vscode.commands.registerCommand('projectOutline.refresh', (rev) => {
        refreshedArg = rev;
        revision++;
        emitter.fire(undefined);
      });
      await rpc.handleIncomingRequest('commands.executeCommand', {
        command: childNodes[0].command.command,
        args: childNodes[0].command.arguments,
      });
      assert.strictEqual(refreshedArg, 1);
      assert.ok(calls.some((c) => c.method === 'treeView.onDidChangeTreeData'));

      const updatedRoots = await rpc.handleIncomingRequest('treeView.getChildren', {
        providerId: 'projectOutlineView',
        element: null,
      });
      assert.strictEqual(updatedRoots[0].label, 'src (rev 2)');

      cmdDisp.dispose();
      disp.dispose();
    } finally {
      restore();
    }
  });

  test('cross-platform Node polyfill sandbox workload', async () => {
    const hostRoot = extHostDir();
    const vfs = new Map();

    const { restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'fs.writeFile') {
          vfs.set(params.path, params.data);
          return { written: true };
        }
        if (method === 'fs.readFile') {
          if (!vfs.has(params.path)) {
            return { error: { code: 'ENOENT', message: `Missing: ${params.path}` } };
          }
          return vfs.get(params.path);
        }
        if (method === 'process.exec') {
          return { pid: 1001, exitCode: 0, stdout: 'node-compat-ok\n', stderr: '' };
        }
        return null;
      },
    });

    try {
      const BufferMod = require(path.join(hostRoot, 'node-compat', 'buffer.js'));
      const urlMod = require(path.join(hostRoot, 'node-compat', 'url.js'));
      const utilMod = require(path.join(hostRoot, 'node-compat', 'util.js'));
      const osMod = require(path.join(hostRoot, 'node-compat', 'os.js'));
      const cryptoMod = require(path.join(hostRoot, 'node-compat', 'crypto.js'));
      const cpMod = require(path.join(hostRoot, 'node-compat', 'child_process.js'));
      const pathMod = require(path.join(hostRoot, 'node-compat', 'path.js'));
      const fsCompat = require(path.join(hostRoot, 'node-compat', 'fs.js'));
      const BufferCtor = BufferMod.Buffer || BufferMod;
      const payload = BufferCtor.from('RustCode Sandbox Workload', 'utf8');
      const hmac = cryptoMod.createHmac('sha256', 'secret-key').update(payload).digest('hex');
      assert.strictEqual(hmac.length, 64);

      const targetUrl = urlMod.pathToFileURL(
        process.platform === 'win32' ? 'C:\\sandbox\\artifact.json' : '/sandbox/artifact.json'
      );
      const fsPath = urlMod.fileURLToPath(targetUrl);
      const outPath = pathMod.join(pathMod.dirname(fsPath), 'artifact.json');

      await fsCompat.promises.writeFile(outPath, JSON.stringify({ hmac, os: osMod.platform() }), 'utf8');
      const saved = await fsCompat.promises.readFile(outPath, 'utf8');
      assert.ok(saved.includes(hmac));

      const out = await utilMod.promisify(cpMod.exec)('echo node-compat-ok');
      assert.ok(String(out.stdout || out).includes('node-compat-ok'));

      await assert.rejects(
        () => fsCompat.promises.readFile('/sandbox/does-not-exist.json', 'utf8'),
        (err) => err && err.code === 'ENOENT'
      );
    } finally {
      restore();
    }
  });

  test('workspace settings live update + QuickPick + InputBox prompt flow', async () => {
    const settings = { editor: { fontSize: 14, minimap: { enabled: true } } };
    const { vscode, rpc, restore } = loadExtHost({
      mockRpc: (method, params) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'workspace.getConfiguration') {
          return params && params.section === 'editor' ? settings.editor : settings;
        }
        if (method === 'workspace.updateConfiguration') {
          if (params.key === 'editor.fontSize') settings.editor.fontSize = params.value;
          return { updated: true };
        }
        if (method === 'window.showQuickPick') return 'Dark+';
        if (method === 'window.showInputBox') {
          return params.options && params.options.value !== undefined ? params.options.value : '16';
        }
        if (method === 'commands.executeCommand') return { executed: params.command };
        return null;
      },
    });

    try {
      let configChanged = false;
      const disp = vscode.workspace.onDidChangeConfiguration((e) => {
        if (e.affectsConfiguration('editor.fontSize')) configChanged = true;
      });

      const themePick = await vscode.window.showQuickPick(['Dark+', 'Light+'], { placeHolder: 'Choose theme' });
      assert.strictEqual(themePick, 'Dark+');

      const fontInput = await vscode.window.showInputBox({
        prompt: 'Enter editor font size',
        value: '16',
        validateInput: (v) => (/^\d+$/.test(v) ? null : 'Must be numeric'),
      });
      assert.strictEqual(fontInput, '16');

      await vscode.workspace.getConfiguration('editor').update('fontSize', Number(fontInput), vscode.ConfigurationTarget.Workspace);
      rpc.dispatchNotification('workspace.onDidChangeConfiguration', { affectedKeys: ['editor.fontSize'] });
      assert.strictEqual(configChanged, true);
      assert.strictEqual(vscode.workspace.getConfiguration('editor').get('fontSize'), 16);

      const toggleRes = await vscode.commands.executeCommand('workbench.action.togglePanel');
      assert.deepStrictEqual(toggleRes, { executed: 'workbench.action.togglePanel' });
      disp.dispose();
    } finally {
      restore();
    }
  });

  test('error recovery across bad FS, unknown commands, and cancelled tokens', async () => {
    let rpcCalledWhenCancelled = false;
    const { vscode, restore } = loadExtHost({
      mockRpc: (method) => {
        if (method === 'extensions.getAll') return [];
        if (method === 'window.showQuickPick' || method === 'window.showInputBox') {
          rpcCalledWhenCancelled = true;
        }
        if (method === 'fs.readFile') {
          return { error: { code: 'EACCES', message: 'Sandbox traversal denied' } };
        }
        if (method === 'commands.executeCommand') {
          return { error: { code: 'ERR_UNKNOWN_COMMAND', message: 'Unknown command' } };
        }
        return null;
      },
    });

    try {
      const fsCompat = require(path.join(extHostDir(), 'node-compat', 'fs.js'));

      const cts = new vscode.CancellationTokenSource();
      cts.cancel();
      const qpRes = await vscode.window.showQuickPick(['a', 'b'], {}, cts.token);
      const ibRes = await vscode.window.showInputBox({}, cts.token);
      assert.strictEqual(qpRes, undefined);
      assert.strictEqual(ibRes, undefined);
      assert.strictEqual(rpcCalledWhenCancelled, false, 'Cancelled token must not invoke prompt RPC');

      await assert.rejects(
        () => fsCompat.promises.readFile('../../secret.txt', 'utf8'),
        (err) => err && err.code === 'EACCES'
      );

      await assert.rejects(
        () => vscode.commands.executeCommand('does.not.exist'),
        (err) => err && err.code === 'ERR_UNKNOWN_COMMAND'
      );
    } finally {
      restore();
    }
  });
});

describe('live extension host child process workflows', () => {
  test('live Node ext-host process activates extension, runs require(vscode), and roundtrips Webview postMessage', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode_js_exthost_'));
    let host = null;
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'package.json'),
        JSON.stringify({
          name: 'live-webview-ext',
          publisher: 'RustCode',
          version: '1.0.0',
          main: './extension.js',
          activationEvents: ['*'],
        })
      );
      fs.writeFileSync(
        path.join(tmpDir, 'extension.js'),
        `const vscode = require('vscode');
exports.activate = (context) => {
  const received = [];
  const panel = vscode.window.createWebviewPanel('live.view', 'Live Panel', 1, { enableScripts: true });
  panel.webview.onDidReceiveMessage((m) => received.push(m));
  panel.webview.postMessage({ fromExt: true });
  context.subscriptions.push(
    panel,
    vscode.commands.registerCommand('live.getWebviewMsgs', () => received)
  );
  return { activated: true };
};
`
      );

      host = spawnExtHostClient();
      const postedToWebview = [];

      host.setHostHandler((method, params) => {
        if (method === 'extensions.getAll') {
          return [{
            id: 'RustCode.live-webview-ext',
            extensionPath: tmpDir,
            isActive: false,
            packageJSON: { main: './extension.js' },
          }];
        }
        if (method === 'workspace.getWorkspaceFolders') return [];
        if (method === 'env.getEnvironment') return { appRoot: REPO_ROOT, shell: 'sh', uriScheme: 'rustcode', language: 'en' };
        if (method === 'window.postMessageToWebview') {
          postedToWebview.push(params);
          return true;
        }
        return null;
      });

      const actRes = await host.sendRequest('extensions.activate', {
        id: 'RustCode.live-webview-ext',
        extensionPath: tmpDir,
        main: './extension.js',
      });
      assert.equal(actRes.activated, true);

      for (let i = 0; i < 20; i++) {
        const hasCreate = host.notifications.some((n) => n.channel === 'window.createWebviewPanel');
        if (hasCreate && postedToWebview.length > 0) break;
        await new Promise((r) => setTimeout(r, 20));
      }

      const createNotif = host.notifications.find((n) => n.channel === 'window.createWebviewPanel');
      assert.ok(createNotif && createNotif.data && createNotif.data.id, 'expected window.createWebviewPanel notification');
      const panelId = createNotif.data.id;
      assert.equal(createNotif.data.viewType, 'live.view');
      assert.equal(postedToWebview.length, 1);
      assert.equal(postedToWebview[0].id, panelId);
      assert.deepEqual(postedToWebview[0].message, { fromExt: true });

      host.sendNotification(`webview.onDidReceiveMessage.${panelId}`, {
        fromWebview: 'hello',
      });
      await new Promise((r) => setTimeout(r, 40));

      const msgs = await host.sendRequest('commands.executeCommand', {
        command: 'live.getWebviewMsgs',
        args: [],
      });
      assert.deepEqual(msgs, [{ fromWebview: 'hello' }]);
    } finally {
      if (host) await host.close();
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  test('live Node ext-host unexpected termination is detected cleanly and allows fresh respawn', async () => {
    const host1 = spawnExtHostClient();
    try {
      const exitPromise = new Promise((resolve) => {
        host1.child.once('exit', (code, signal) => resolve({ code, signal }));
      });
      host1.child.kill('SIGTERM');
      const exitInfo = await exitPromise;
      assert.ok(exitInfo.code !== null || exitInfo.signal !== null);
    } finally {
      await host1.close();
    }

    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode_js_respawn_'));
    let host2 = null;
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'package.json'),
        JSON.stringify({
          name: 'respawn-cmd-ext',
          publisher: 'RustCode',
          version: '1.0.0',
          main: './extension.js',
          activationEvents: ['*'],
        })
      );
      fs.writeFileSync(
        path.join(tmpDir, 'extension.js'),
        `const vscode = require('vscode');
exports.activate = (context) => {
  context.subscriptions.push(
    vscode.commands.registerCommand('live.respawnEcho', (arg) => ({ echoed: arg }))
  );
  return { ready: true };
};
`
      );

      host2 = spawnExtHostClient();
      host2.setHostHandler((method) => {
        if (method === 'extensions.getAll') {
          return [{
            id: 'RustCode.respawn-cmd-ext',
            extensionPath: tmpDir,
            isActive: false,
            packageJSON: { main: './extension.js' },
          }];
        }
        if (method === 'workspace.getWorkspaceFolders') return [];
        if (method === 'env.getEnvironment') return { appRoot: REPO_ROOT, shell: 'sh', uriScheme: 'rustcode', language: 'en' };
        return null;
      });

      const ping = await host2.sendRequest('extHost.ping', { probe: 'respawn' });
      assert.equal(ping.pong, true);

      const act = await host2.sendRequest('extensions.activate', {
        id: 'RustCode.respawn-cmd-ext',
        extensionPath: tmpDir,
        main: './extension.js',
      });
      assert.equal(act.activated, true);

      for (let i = 0; i < 20; i++) {
        if (
          host2.notifications.some(
            (n) => n.channel === 'commands.registerCommand' && n.data && n.data.command === 'live.respawnEcho'
          )
        ) {
          break;
        }
        await new Promise((r) => setTimeout(r, 20));
      }
      assert.ok(
        host2.notifications.some(
          (n) => n.channel === 'commands.registerCommand' && n.data && n.data.command === 'live.respawnEcho'
        ),
        'expected commands.registerCommand notification'
      );

      const execRes = await host2.sendRequest('commands.executeCommand', {
        command: 'live.respawnEcho',
        args: ['ok'],
      });
      assert.deepEqual(execRes, { echoed: 'ok' });
    } finally {
      if (host2) await host2.close();
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
