'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

describe('vscode.scm API', () => {
  test('SourceControl, inputBox, quickDiffProvider, ResourceGroup, acceptInput null, actionButton, and historyProvider', async () => {
    const sc = vscode.scm.createSourceControl('git', 'Git', vscode.Uri.file('/workspace'));
    sc.inputBox.value = 'feat: test';
    sc.quickDiffProvider = {
      provideOriginalResource(docUri) {
        return vscode.Uri.parse('git:' + docUri);
      },
    };
    const scGroup = sc.createResourceGroup('workingTree', 'Changes');
    scGroup.resourceStates = [{ resourceUri: vscode.Uri.file('/workspace/main.rs') }];
    assert.strictEqual(vscode.scm.inputBox.value, 'feat: test');

    const origRes = await rpc.handleIncomingRequest('scm.provideOriginalResource', {
      providerId: 'git',
      uri: 'file:///workspace/main.rs',
    });
    assert.ok(origRes && origRes.scheme === 'git');

    const acceptNullRes = await rpc.handleIncomingRequest('scm.acceptInput', {
      providerId: 'git',
      value: null,
    });
    assert.strictEqual(sc.inputBox.value, 'feat: test');
    assert.strictEqual(acceptNullRes.value, 'feat: test');
    scGroup.dispose();
    sc.dispose();

    const sc2 = vscode.scm.createSourceControl('git2', 'Git2', vscode.Uri.file('/repo'));
    sc2.actionButton = { command: { title: 'Commit', command: 'git.commit' }, enabled: true };
    sc2.historyProvider = { provideHistoryItems: () => [{ id: 'abc123', message: 'init' }] };
    const histItems = await rpc.handleIncomingRequest('scm.provideHistoryItems', { providerId: 'git2' });
    assert.ok(Array.isArray(histItems) && histItems[0].id === 'abc123');
    sc2.dispose();
  });
});

describe('vscode.debug API', () => {
  test('configuration provider, adapter descriptor factory, breakpoints, DataBreakpoint, customRequest, activeStackItem, tracker factory, and inline adapter', async () => {
    const dbgCfgDisp = vscode.debug.registerDebugConfigurationProvider('lldb', {
      provideDebugConfigurations() {
        return [{ type: 'lldb', name: 'Launch', request: 'launch' }];
      },
      resolveDebugConfiguration(_folder, config) {
        return { ...config, stopOnEntry: true };
      },
      resolveDebugConfigurationWithSubstitutedVariables(_folder, config) {
        return { ...config, substituted: true };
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
    assert.strictEqual(vscode.debug.breakpoints.length, 2);

    const providedCfgs = await rpc.handleIncomingRequest('debug.provideDebugConfigurations', {
      debugType: 'lldb',
    });
    assert.ok(Array.isArray(providedCfgs) && providedCfgs.length === 1);

    const resolvedCfg = await rpc.handleIncomingRequest('debug.resolveDebugConfiguration', {
      debugType: 'lldb',
      debugConfiguration: { type: 'lldb', name: 'Launch', request: 'launch' },
    });
    assert.strictEqual(resolvedCfg.stopOnEntry, true);

    const substitutedCfg = await rpc.handleIncomingRequest('debug.resolveDebugConfigurationWithSubstitutedVariables', {
      debugType: 'lldb',
      debugConfiguration: { type: 'lldb', name: 'Launch', request: 'launch' },
    });
    assert.strictEqual(substitutedCfg.substituted, true);

    const adapterDesc = await rpc.handleIncomingRequest('debug.createDebugAdapterDescriptor', {
      debugType: 'lldb',
      session: { id: 'dbg_1', type: 'lldb', name: 'Launch' },
    });
    assert.strictEqual(adapterDesc.command, 'lldb-vscode');

    vscode.debug.removeBreakpoints([sbp, fbp]);
    assert.strictEqual(vscode.debug.breakpoints.length, 0);
    dbgFactoryDisp.dispose();
    dbgCfgDisp.dispose();

    const savedCall = rpc.call;
    const captured = [];
    rpc.call = async (method, params) => {
      captured.push({ method, params });
      if (method === 'debug.customRequest') return { ok: true, cmd: params.command };
      return null;
    };
    try {
      const dbp = new vscode.DataBreakpoint(
        'x',
        'addr:0x1',
        false,
        [vscode.DataBreakpointAccessType.Write],
        vscode.DataBreakpointAccessType.Write
      );
      assert.strictEqual(dbp.toJSON().kind, 'data');
      assert.strictEqual(dbp.dataId, 'addr:0x1');

      rpc.dispatchNotification('debug.onDidStartDebugSession', { id: 'ds_1', type: 'node', name: 'App' });
      const custRes = await vscode.debug.activeDebugSession.customRequest('evaluate', { expression: '1+1' });
      assert.strictEqual(custRes.ok, true);
      assert.strictEqual(custRes.cmd, 'evaluate');

      rpc.dispatchNotification('debug.onDidChangeActiveStackItem', { sessionId: 'ds_1', threadId: 1, frameId: 2 });
      assert.ok(vscode.debug.activeStackItem instanceof vscode.DebugStackFrame);
      assert.strictEqual(vscode.debug.activeStackItem.frameId, 2);

      let trackerSawMsg = null;
      const trkDisp = vscode.debug.registerDebugAdapterTrackerFactory('node', {
        createDebugAdapterTracker: () => ({ onDidSendMessage(m) { trackerSawMsg = m; } }),
      });
      await rpc.handleIncomingRequest('debug.createDebugAdapterTracker', {
        debugType: 'node',
        session: { id: 'ds_1', type: 'node', name: 'App' },
      });
      await rpc.handleIncomingRequest('debug.trackerEvent', {
        sessionId: 'ds_1',
        event: 'onDidSendMessage',
        message: { seq: 7 },
      });
      assert.ok(trackerSawMsg && trackerSawMsg.seq === 7);
      trkDisp.dispose();

      const inlineEmitter = new vscode.EventEmitter();
      let inlineGot = null;
      const inlineImpl = new vscode.DebugAdapterInlineImplementation({
        onDidSendMessage: inlineEmitter.event,
        handleMessage(msg) { inlineGot = msg; },
        dispose() {},
      });
      inlineEmitter.fire({ type: 'event', event: 'initialized' });
      assert.ok(captured.some((r) => r.method === 'debug.inlineAdapterMessage' && r.params.adapterId === inlineImpl.adapterId));
      await rpc.handleIncomingRequest('debug.sendInlineAdapterMessage', {
        adapterId: inlineImpl.adapterId,
        message: { command: 'threads' },
      });
      assert.ok(inlineGot && inlineGot.command === 'threads');
      await rpc.handleIncomingRequest('debug.disposeInlineAdapter', { adapterId: inlineImpl.adapterId });
    } finally {
      rpc.call = savedCall;
    }
  });
});

describe('vscode.tasks API', () => {
  test('registerTaskProvider, provideTasks, resolveTask, fetchTasks, and CustomExecution handleInput', async () => {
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
    try {
      const providedTasks = await rpc.handleIncomingRequest('tasks.provideTasks', { taskType: 'cargo' });
      assert.ok(Array.isArray(providedTasks) && providedTasks.length === 1);
      const resolvedTask = await rpc.handleIncomingRequest('tasks.resolveTask', {
        taskType: 'cargo',
        task: cargoTask,
      });
      assert.strictEqual(resolvedTask.name, 'cargo test');
    } finally {
      taskDisp.dispose();
    }

    let customTaskInput = '';
    const taskPDisp = vscode.tasks.registerTaskProvider('demo', {
      provideTasks: () => [
        new vscode.Task(
          { type: 'demo' },
          vscode.TaskScope.Workspace,
          'run-demo',
          'demo',
          new vscode.CustomExecution(async () => ({
            onDidWrite: new vscode.EventEmitter().event,
            onDidClose: new vscode.EventEmitter().event,
            open() {},
            close() {},
            handleInput(d) { customTaskInput += d; },
          }))
        ),
      ],
      resolveTask: (t) => t,
    });
    try {
      const fetchedTasks = await vscode.tasks.fetchTasks({ type: 'demo' });
      assert.strictEqual(fetchedTasks.length, 1);
      assert.strictEqual(fetchedTasks[0].name, 'run-demo');
      const tExec = await vscode.tasks.executeTask(fetchedTasks[0]);
      await new Promise((r) => setTimeout(r, 15));
      await rpc.handleIncomingRequest('tasks.customExecutionInput', { id: tExec.id, data: 'y\n' });
      assert.strictEqual(customTaskInput, 'y\n');
      tExec.terminate();
    } finally {
      taskPDisp.dispose();
    }
  });
});

describe('vscode.tests API', () => {
  test('TestController, TestItem toJSON, resolveChildren, refreshTests, runTests, live mutation sync, and FileCoverage', async () => {
    const testCtrl = vscode.tests.createTestController('rust-tests', 'Rust Tests');
    let refreshed = false;
    let resolvedFor = null;
    testCtrl.refreshHandler = () => { refreshed = true; };
    testCtrl.resolveHandler = (item) => { resolvedFor = item ? item.id : null; };
    const testItem = testCtrl.createTestItem('unit_1', 'test_one', vscode.Uri.file('/workspace/lib.rs'));
    testCtrl.items.replace([testItem]);
    assert.strictEqual(testItem.toJSON().parent, undefined, 'TestItem.toJSON must strip parent');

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
    try {
      await rpc.handleIncomingRequest('tests.resolveChildren', {
        controllerId: 'rust-tests',
        itemId: 'unit_1',
      });
      assert.strictEqual(resolvedFor, 'unit_1');

      await rpc.handleIncomingRequest('tests.refreshTests', {
        controllerId: 'rust-tests',
      });
      assert.strictEqual(refreshed, true);

      await rpc.handleIncomingRequest('tests.runTests', {
        controllerId: 'rust-tests',
        request: { profileId: runProfile.id },
      });
      assert.strictEqual(testsRan, 1);
    } finally {
      runProfile.dispose();
      testCtrl.dispose();
    }

    const savedCall = rpc.call;
    const captured = [];
    rpc.call = async (method, params) => {
      captured.push({ method, params });
      return null;
    };
    try {
      const covCtrl = vscode.tests.createTestController('cov-ctrl', 'Cov');
      const covItem = covCtrl.createTestItem('t1', 'initial', vscode.Uri.file('/proj/demo.ts'));
      covCtrl.items.add(covItem);
      covItem.busy = true;
      covItem.label = 'updated-label';
      assert.ok(captured.some((r) => r.method === 'tests.updateTestItem' && r.params.patch.label === 'updated-label'));

      const fileCov = vscode.FileCoverage.fromDetails(vscode.Uri.file('/proj/demo.ts'), [
        new vscode.StatementCoverage(1, new vscode.Position(0, 0), [
          new vscode.BranchCoverage(1, new vscode.Position(0, 0), 'then'),
          new vscode.BranchCoverage(0, new vscode.Position(0, 5), 'else'),
        ]),
        new vscode.DeclarationCoverage('fnA', true, new vscode.Range(0, 0, 1, 0)),
      ]);
      assert.strictEqual(fileCov.statementCoverage.covered, 1);
      assert.strictEqual(fileCov.branchCoverage.covered, 1);
      assert.strictEqual(fileCov.branchCoverage.total, 2);
      assert.strictEqual(fileCov.declarationCoverage.covered, 1);

      const covRun = covCtrl.createTestRun(new vscode.TestRunRequest());
      covRun.addCoverage(fileCov);
      assert.ok(captured.some((r) => r.method === 'tests.addCoverage'));
      covRun.end();
      covCtrl.dispose();
    } finally {
      rpc.call = savedCall;
    }
  });
});
