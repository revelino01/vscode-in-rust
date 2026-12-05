'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

describe('Terminal shell integration events and TestRun profile/cancel RPC wiring', () => {
  test('forwards window.onDid{ChangeTerminalShellIntegration,StartTerminalShellExecution,EndTerminalShellExecution}', () => {
    const changes = [];
    const starts = [];
    const ends = [];
    const d1 = vscode.window.onDidChangeTerminalShellIntegration((e) => changes.push(e));
    const d2 = vscode.window.onDidStartTerminalShellExecution((e) => starts.push(e));
    const d3 = vscode.window.onDidEndTerminalShellExecution((e) => ends.push(e));

    try {
      rpc.dispatchNotification('window.onDidOpenTerminal', {
        id: 'si_term_1',
        name: 'Shell Integration Term',
      });
      rpc.dispatchNotification('window.onDidChangeTerminalShellIntegration', {
        terminalId: 'si_term_1',
        shellIntegration: { cwd: '/tmp/workspace' },
      });
      rpc.dispatchNotification('window.onDidStartTerminalShellExecution', {
        terminalId: 'si_term_1',
        execution: { commandLine: { value: 'cargo test' }, cwd: '/tmp/workspace' },
      });
      rpc.dispatchNotification('window.onDidEndTerminalShellExecution', {
        terminalId: 'si_term_1',
        execution: { commandLine: { value: 'cargo test' } },
        exitCode: 0,
      });

      assert.strictEqual(changes.length, 1);
      assert.strictEqual(changes[0].terminal.id, 'si_term_1');
      assert.strictEqual(starts.length, 1);
      assert.strictEqual(starts[0].execution.commandLine.value, 'cargo test');
      assert.strictEqual(ends.length, 1);
      assert.strictEqual(ends[0].exitCode, 0);
    } finally {
      d1.dispose();
      d2.dispose();
      d3.dispose();
      rpc.dispatchNotification('window.onDidCloseTerminal', { id: 'si_term_1' });
    }
  });

  test('selects matching TestRunProfile kind and cancels active TestRun via tests.cancelTestRun', async () => {
    const controller = vscode.tests.createTestController('ctrl_wiring', 'Wiring Tests');
    const invoked = [];
    let activeRun = null;

    controller.createRunProfile(
      'Run',
      vscode.TestRunProfileKind.Run,
      (req) => invoked.push({ profile: 'run', req }),
      true
    );
    controller.createRunProfile(
      'Debug',
      vscode.TestRunProfileKind.Debug,
      (req) => invoked.push({ profile: 'debug', req }),
      true
    );
    controller.createRunProfile(
      'Coverage',
      vscode.TestRunProfileKind.Coverage,
      (req) => {
        activeRun = controller.createTestRun(req, 'cov-run');
        invoked.push({ profile: 'coverage', req });
      },
      true
    );

    try {
      await rpc.handleIncomingRequest('tests.runTests', {
        controllerId: 'ctrl_wiring',
        providerId: 'ctrl_wiring',
        request: { kind: vscode.TestRunProfileKind.Debug, include: ['t1'] },
      });
      await rpc.handleIncomingRequest('tests.runTests', {
        controllerId: 'ctrl_wiring',
        providerId: 'ctrl_wiring',
        request: { kind: vscode.TestRunProfileKind.Coverage },
      });
      assert.strictEqual(invoked.length, 2);
      assert.strictEqual(invoked[0].profile, 'debug');
      assert.strictEqual(invoked[1].profile, 'coverage');
      assert.ok(activeRun);
      assert.strictEqual(activeRun.token.isCancellationRequested, false);

      const otherController = vscode.tests.createTestController('ctrl_other', 'Other Tests');
      try {
        const foreignCancel = await rpc.handleIncomingRequest('tests.cancelTestRun', {
          controllerId: 'ctrl_other',
          providerId: 'ctrl_other',
          runId: activeRun._id,
        });
        assert.strictEqual(foreignCancel.cancelled, false);
        assert.strictEqual(activeRun.token.isCancellationRequested, false);
      } finally {
        otherController.dispose();
      }

      const cancelRes = await rpc.handleIncomingRequest('tests.cancelTestRun', {
        controllerId: 'ctrl_wiring',
        providerId: 'ctrl_wiring',
        runId: activeRun._id,
      });
      assert.strictEqual(cancelRes.cancelled, true);
      assert.strictEqual(activeRun.token.isCancellationRequested, true);
      activeRun.end();
    } finally {
      controller.dispose();
    }
  });
});
