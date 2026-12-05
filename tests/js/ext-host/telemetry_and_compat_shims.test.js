'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

describe('vscode.env.createTelemetryLogger', () => {
  test('is disabled by default, honors telemetry state changes, options, and dispose()', () => {
    const events = [];
    const errors = [];
    let flushed = 0;
    const sender = {
      sendEventData(name, data) {
        events.push({ name, data });
      },
      sendErrorData(err, data) {
        errors.push({ err, data });
      },
      flush() {
        flushed += 1;
        return Promise.resolve();
      },
    };

    const prevEnabled = vscode.env.isTelemetryEnabled;
    vscode.env._hydrate({ isTelemetryEnabled: false });

    const logger = vscode.env.createTelemetryLogger(sender);
    const bareLogger = vscode.env.createTelemetryLogger(sender, {
      ignoreBuiltInCommonProperties: true,
      ignoreUnhandledErrors: true,
    });
    const stateChanges = [];
    const sub = logger.onDidChangeEnableStates((l) => {
      stateChanges.push({ usage: l.isUsageEnabled, errors: l.isErrorsEnabled });
    });

    try {
      assert.strictEqual(vscode.env.isTelemetryEnabled, false);
      assert.strictEqual(logger.isUsageEnabled, false);
      assert.strictEqual(logger.isErrorsEnabled, false);
      assert.strictEqual(logger.ignoreUnhandledErrors, false);
      assert.strictEqual(bareLogger.ignoreUnhandledErrors, true);

      // Suppressed while telemetry is disabled.
      logger.logUsage('activate', { custom: 1 });
      logger.logError(new Error('ignored'));
      assert.strictEqual(events.length, 0);
      assert.strictEqual(errors.length, 0);

      // Enabling telemetry fires onDidChangeEnableStates and forwards enriched payloads.
      vscode.env._hydrate({ isTelemetryEnabled: true });
      assert.strictEqual(logger.isUsageEnabled, true);
      assert.strictEqual(logger.isErrorsEnabled, true);
      assert.deepStrictEqual(stateChanges, [{ usage: true, errors: true }]);

      logger.logUsage('activate', { custom: 42 });
      assert.strictEqual(events.length, 1);
      assert.strictEqual(events[0].name, 'activate');
      assert.strictEqual(events[0].data.custom, 42);
      assert.strictEqual(events[0].data['common.vscodeversion'], '1.100.0');

      bareLogger.logUsage('raw', { only: 'mine' });
      assert.strictEqual(events.length, 2);
      assert.deepStrictEqual(events[1].data, { only: 'mine' });

      logger.logError('named-error', { code: 'E1' });
      assert.strictEqual(events.length, 3);
      assert.strictEqual(events[2].name, 'named-error');

      const boom = new Error('boom');
      logger.logError(boom, { phase: 'init' });
      assert.strictEqual(errors.length, 1);
      assert.strictEqual(errors[0].err, boom);
      assert.strictEqual(errors[0].data.phase, 'init');

      // Disposing suppresses further events and invokes sender.flush().
      logger.dispose();
      assert.strictEqual(logger.isUsageEnabled, false);
      assert.strictEqual(logger.isErrorsEnabled, false);
      assert.strictEqual(flushed, 1);
      logger.logUsage('after-dispose', {});
      assert.strictEqual(events.length, 3);
    } finally {
      sub.dispose();
      logger.dispose();
      bareLogger.dispose();
      vscode.env._hydrate({ isTelemetryEnabled: prevEnabled });
    }
  });
});

describe('vscode.workspace.registerNotebookSerializer alias', () => {
  test('registers and disposes serializer proxy via canonical notebooks implementation', async () => {
    assert.strictEqual(typeof vscode.workspace.registerNotebookSerializer, 'function');
    const disp = vscode.workspace.registerNotebookSerializer('rest-book-test', {
      deserializeNotebook(bytes) {
        const text = Buffer.from(bytes).toString('utf8');
        return new vscode.NotebookData([
          new vscode.NotebookCellData(vscode.NotebookCellKind.Code, text, 'http'),
        ]);
      },
      serializeNotebook(data) {
        return Buffer.from(data.cells.map((c) => c.value).join('\n'), 'utf8');
      },
    });
    try {
      const nb = await rpc.invokeProvider(
        'NotebookSerializer',
        'rest-book-test',
        'deserializeNotebook',
        Array.from(Buffer.from('GET https://example.com', 'utf8'))
      );
      assert.ok(nb && Array.isArray(nb.cells) && nb.cells.length === 1);
      assert.strictEqual(nb.cells[0].value, 'GET https://example.com');
    } finally {
      disp.dispose();
    }
    await assert.rejects(
      () =>
        rpc.invokeProvider(
          'NotebookSerializer',
          'rest-book-test',
          'deserializeNotebook',
          []
        ),
      /Provider not found: NotebookSerializer:rest-book-test/
    );
  });
});

describe('vscode.lm inert compatibility shim', () => {
  test('exposes inert registerTool/selectChatModels/tools without enabling AI features', async () => {
    assert.ok(vscode.lm && typeof vscode.lm === 'object');
    assert.deepStrictEqual(vscode.lm.tools, []);
    assert.strictEqual(typeof vscode.lm.onDidChangeChatModels, 'function');
    assert.deepStrictEqual(await vscode.lm.selectChatModels({}), []);
    const disp = vscode.lm.registerTool('codelldb_session_info', { invoke: () => null });
    assert.strictEqual(typeof disp.dispose, 'function');
    assert.doesNotThrow(() => disp.dispose());
  });
});

describe('EventEmitter detached callbacks and extension packageJSON hydration', () => {
  test('EventEmitter fire, event, and dispose work when detached from receiver', () => {
    const emitter = new vscode.EventEmitter();
    const received = [];
    const { event, fire, dispose } = emitter;
    const sub = event((v) => received.push(v));
    const foreign = { fire, dispose };
    foreign.fire('alpha');
    fire('beta');
    assert.deepStrictEqual(received, ['alpha', 'beta']);
    foreign.dispose();
    fire('after-dispose');
    assert.deepStrictEqual(received, ['alpha', 'beta']);
    sub.dispose();
  });

  test('extension metadata merges extra top-level keys (such as aiKey) from disk package.json', () => {
    const fs = require('fs');
    const os = require('os');
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-pkg-merge-'));
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'package.json'),
        JSON.stringify({
          name: 'hex-demo',
          publisher: 'demo',
          version: '1.0.0',
          aiKey: 'test-ai-key-123',
        })
      );
      const prevAll = vscode.extensions.all.slice();
      try {
        vscode.extensions._setAll([
          {
            id: 'demo.hex-demo',
            extensionPath: tmpDir,
            packageJSON: { name: 'hex-demo', publisher: 'demo', version: '1.0.0' },
          },
        ]);
        const ext = vscode.extensions.getExtension('demo.hex-demo');
        assert.ok(ext);
        assert.strictEqual(ext.packageJSON.aiKey, 'test-ai-key-123');
      } finally {
        vscode.extensions.all.length = 0;
        vscode.extensions.all.push(...prevAll);
      }
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
