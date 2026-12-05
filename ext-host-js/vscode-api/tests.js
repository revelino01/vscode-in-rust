// vscode.tests API implementation

const rpc = require('../rpc-bridge');
const { Disposable, CancellationTokenSource, EventEmitter, Uri } = require('./types');

const TestRunProfileKind = {
  Run: 1,
  Debug: 2,
  Coverage: 3,
};

function _uriToString(uri) {
  if (!uri) return undefined;
  return typeof uri.toString === 'function' ? uri.toString() : String(uri);
}

function _toUriObject(uri) {
  if (!uri) return undefined;
  if (uri instanceof Uri) return uri;
  if (typeof uri === 'string') {
    return uri.indexOf('://') !== -1 ? Uri.parse(uri) : Uri.file(uri);
  }
  if (typeof uri === 'object' && typeof uri.scheme === 'string') {
    return Uri.from(uri);
  }
  return Uri.file(String(uri));
}

class TestCoverageCount {
  constructor(covered, total) {
    this.covered = Math.max(0, Number(covered) || 0);
    this.total = Math.max(0, Number(total) || 0);
  }
}

class BranchCoverage {
  constructor(executed, location, label) {
    this.executed = executed;
    this.location = location;
    this.label = label;
  }
}

class StatementCoverage {
  constructor(executed, location, branches = []) {
    this.executed = executed;
    this.location = location;
    this.branches = Array.isArray(branches) ? branches.slice() : [];
  }
}

class DeclarationCoverage {
  constructor(name, executed, location) {
    this.name = String(name ?? '');
    this.executed = executed;
    this.location = location;
  }
}

class FileCoverage {
  constructor(uri, statementCoverage, branchCoverage, declarationCoverage, includesTests) {
    this.uri = _toUriObject(uri);
    this.statementCoverage = statementCoverage || new TestCoverageCount(0, 0);
    this.branchCoverage = branchCoverage;
    this.declarationCoverage = declarationCoverage;
    this.includesTests = Array.isArray(includesTests) ? includesTests.slice() : undefined;
  }

  static fromDetails(uri, details = []) {
    let stmtCovered = 0;
    let stmtTotal = 0;
    let branchCovered = 0;
    let branchTotal = 0;
    let declCovered = 0;
    let declTotal = 0;

    for (const d of details || []) {
      if (d instanceof StatementCoverage) {
        stmtTotal += 1;
        if (d.executed === true || (typeof d.executed === 'number' && d.executed > 0)) {
          stmtCovered += 1;
        }
        if (Array.isArray(d.branches)) {
          for (const b of d.branches) {
            branchTotal += 1;
            if (b && (b.executed === true || (typeof b.executed === 'number' && b.executed > 0))) {
              branchCovered += 1;
            }
          }
        }
      } else if (d instanceof DeclarationCoverage) {
        declTotal += 1;
        if (d.executed === true || (typeof d.executed === 'number' && d.executed > 0)) {
          declCovered += 1;
        }
      }
    }

    return new FileCoverage(
      uri,
      new TestCoverageCount(stmtCovered, stmtTotal),
      branchTotal > 0 ? new TestCoverageCount(branchCovered, branchTotal) : undefined,
      declTotal > 0 ? new TestCoverageCount(declCovered, declTotal) : undefined
    );
  }

  toJSON() {
    return {
      uri: _uriToString(this.uri),
      statementCoverage: this.statementCoverage,
      branchCoverage: this.branchCoverage,
      declarationCoverage: this.declarationCoverage,
      includesTests: Array.isArray(this.includesTests)
        ? this.includesTests.map((t) => (t && t.id ? t.id : t))
        : undefined,
    };
  }
}

class TestMessage {
  constructor(message) {
    this.message = message;
    this.expectedOutput = undefined;
    this.actualOutput = undefined;
    this.location = undefined;
    this.contextValue = undefined;
  }

  static diff(message, expected, actual) {
    const msg = new TestMessage(message);
    msg.expectedOutput = expected;
    msg.actualOutput = actual;
    return msg;
  }
}

class TestTag {
  constructor(id) {
    this.id = id;
  }
}

class TestRunRequest {
  constructor(include, exclude, profile, continuous = false) {
    this.include = include;
    this.exclude = exclude;
    this.profile = profile;
    this.continuous = Boolean(continuous);
  }

  toJSON() {
    return {
      include: Array.isArray(this.include)
        ? this.include.map((item) => (item && item.id ? item.id : item))
        : undefined,
      exclude: Array.isArray(this.exclude)
        ? this.exclude.map((item) => (item && item.id ? item.id : item))
        : undefined,
      profile: this.profile && this.profile.id ? this.profile.id : undefined,
      continuous: this.continuous,
    };
  }
}

class TestItemCollection {
  constructor(controllerId, parentItem) {
    this._controllerId = controllerId;
    this._parentItem = parentItem || undefined;
    this._items = new Map();
  }

  get size() {
    return this._items.size;
  }

  _sync() {
    if (!this._controllerId) return;
    rpc.fireAndForget('tests.updateItems', {
      controllerId: this._controllerId,
      parentId: this._parentItem ? this._parentItem.id : undefined,
      items: this.toJSON(),
    });
  }

  replace(items) {
    for (const oldItem of this._items.values()) {
      oldItem._attached = false;
    }
    this._items.clear();
    for (const item of items || []) {
      if (item && item.id) {
        if (this._parentItem) {
          item.parent = this._parentItem;
        }
        item._attached = true;
        this._items.set(item.id, item);
      }
    }
    this._sync();
  }

  forEach(callback, thisArg) {
    for (const item of this._items.values()) {
      callback.call(thisArg, item, this);
    }
  }

  add(item) {
    if (!item || !item.id) return;
    if (this._parentItem) {
      item.parent = this._parentItem;
    }
    item._attached = true;
    this._items.set(item.id, item);
    this._sync();
  }

  delete(id) {
    const existing = this._items.get(id);
    const removed = this._items.delete(id);
    if (existing) {
      existing._attached = false;
    }
    if (removed) {
      this._sync();
    }
  }

  get(id) {
    return this._items.get(id);
  }

  [Symbol.iterator]() {
    return this._items.entries();
  }

  toJSON() {
    return Array.from(this._items.values()).map((item) =>
      typeof item.toJSON === 'function' ? item.toJSON() : item
    );
  }
}

class TestItem {
  constructor(id, label, uri, controllerId) {
    this.id = id;
    this._controllerId = controllerId;
    this._attached = false;
    this._label = label;
    this.uri = uri;
    this.children = new TestItemCollection(controllerId, this);
    this.parent = undefined;
    this._tags = [];
    this._canResolveChildren = false;
    this._busy = false;
    this._description = undefined;
    this._sortText = undefined;
    this._range = undefined;
    this._error = undefined;
  }

  _syncField(field, value) {
    if (!this._controllerId || !this._attached) return;
    rpc.fireAndForget('tests.updateTestItem', {
      controllerId: this._controllerId,
      id: this.id,
      patch: { [field]: value },
    });
  }

  get label() { return this._label; }
  set label(v) {
    this._label = String(v ?? '');
    this._syncField('label', this._label);
  }

  get tags() { return this._tags; }
  set tags(v) {
    this._tags = Array.isArray(v) ? v.slice() : [];
    this._syncField('tags', this._tags.map((t) => (t && t.id ? t.id : t)));
  }

  get canResolveChildren() { return this._canResolveChildren; }
  set canResolveChildren(v) {
    this._canResolveChildren = Boolean(v);
    this._syncField('canResolveChildren', this._canResolveChildren);
  }

  get busy() { return this._busy; }
  set busy(v) {
    this._busy = Boolean(v);
    this._syncField('busy', this._busy);
  }

  get description() { return this._description; }
  set description(v) {
    this._description = v;
    this._syncField('description', this._description);
  }

  get sortText() { return this._sortText; }
  set sortText(v) {
    this._sortText = v;
    this._syncField('sortText', this._sortText);
  }

  get range() { return this._range; }
  set range(v) {
    this._range = v;
    this._syncField('range', this._range);
  }

  get error() { return this._error; }
  set error(v) {
    this._error = v;
    const serialized = v && typeof v === 'object' && typeof v.value === 'string' ? v.value : v;
    this._syncField('error', serialized);
  }

  toJSON() {
    return {
      id: this.id,
      label: this._label,
      uri: _uriToString(this.uri),
      children: this.children ? this.children.toJSON() : [],
      tags: this._tags.map((t) => (t && t.id ? t.id : t)),
      canResolveChildren: this._canResolveChildren,
      busy: this._busy,
      description: this._description,
      sortText: this._sortText,
      range: this._range,
      error: this._error,
    };
  }
}

function _normalizeMessages(message) {
  if (!message) return [];
  const list = Array.isArray(message) ? message : [message];
  return list.map((m) => ({
    message: typeof m === 'string' ? m : m && m.message ? String(m.message) : '',
    expectedOutput: m && m.expectedOutput,
    actualOutput: m && m.actualOutput,
    location: m && m.location && typeof m.location.toJSON === 'function' ? m.location.toJSON() : (m && m.location),
  }));
}

let nextRunId = 1;
let nextProfileId = 1;
const _activeTestRuns = new Map();

class TestRun {
  constructor(controllerId, name, persist = true) {
    this._id = `test_run_${nextRunId++}`;
    this._controllerId = controllerId;
    this.name = name;
    this.isPersisted = persist !== false;
    this._cts = new CancellationTokenSource();
    this.token = this._cts.token;
    this._onDidDispose = new EventEmitter();
    this.onDidDispose = this._onDidDispose.event;
    _activeTestRuns.set(this._id, this);
    this._ended = false;
    this._coverage = [];
  }

  _updateState(test, state, extra = {}) {
    if (this._ended) return;
    rpc.fireAndForget('tests.updateTestState', {
      runId: this._id,
      controllerId: this._controllerId,
      testId: test && test.id ? test.id : String(test || ''),
      state,
      ...extra,
    });
  }

  enqueued(test) {
    this._updateState(test, 'enqueued');
  }

  started(test) {
    this._updateState(test, 'started');
  }

  skipped(test) {
    this._updateState(test, 'skipped');
  }

  passed(test, duration) {
    this._updateState(test, 'passed', { duration });
  }

  failed(test, message, duration) {
    this._updateState(test, 'failed', {
      messages: _normalizeMessages(message),
      duration,
    });
  }

  errored(test, message, duration) {
    this._updateState(test, 'errored', {
      messages: _normalizeMessages(message),
      duration,
    });
  }

  appendOutput(output, location, test) {
    if (this._ended) return;
    rpc.fireAndForget('tests.appendRunOutput', {
      runId: this._id,
      controllerId: this._controllerId,
      output: output !== undefined && output !== null ? String(output) : '',
      location: location && typeof location.toJSON === 'function' ? location.toJSON() : location,
      testId: test && test.id ? test.id : undefined,
    });
  }

  addCoverage(fileCoverage) {
    if (this._ended || !fileCoverage) return;
    this._coverage.push(fileCoverage);
    rpc.fireAndForget('tests.addCoverage', {
      runId: this._id,
      controllerId: this._controllerId,
      coverage: typeof fileCoverage.toJSON === 'function' ? fileCoverage.toJSON() : fileCoverage,
    });
  }

  end() {
    if (this._ended) return;
    this._ended = true;
    _activeTestRuns.delete(this._id);
    rpc.fireAndForget('tests.endTestRun', {
      runId: this._id,
      controllerId: this._controllerId,
    });
    this._onDidDispose.fire();
    this._onDidDispose.dispose();
  }
}

class TestRunProfile {
  constructor(controllerId, id, label, kind, runHandler, isDefault, tag, supportsContinuousRun, onDispose) {
    this._controllerId = controllerId;
    this.id = id;
    this.label = label;
    this.kind = kind;
    this.runHandler = runHandler;
    this.isDefault = Boolean(isDefault);
    this.tag = tag;
    this.supportsContinuousRun = Boolean(supportsContinuousRun);
    this.configureHandler = undefined;
    this.loadDetailedCoverage = undefined;
    this.loadDetailedCoverageForTest = undefined;
    this._disposed = false;
    this._onDispose = onDispose || null;
  }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    if (typeof this._onDispose === 'function') {
      this._onDispose();
      this._onDispose = null;
    }
    rpc.fireAndForget('tests.disposeRunProfile', {
      controllerId: this._controllerId,
      id: this.id,
    });
  }
}

function _findTestItem(collection, targetId) {
  if (!collection || !targetId) return undefined;
  const direct = collection.get(targetId);
  if (direct) return direct;
  for (const [, item] of collection) {
    const found = _findTestItem(item.children, targetId);
    if (found) return found;
  }
  return undefined;
}

class TestController {
  constructor(id, label) {
    this.id = id;
    this.label = label;
    this.items = new TestItemCollection(id, null);
    this.resolveHandler = undefined;
    this.refreshHandler = undefined;
    this._profiles = new Map();
    this._disposed = false;
    this._onDispose = null;
  }

  createTestItem(id, label, uri) {
    return new TestItem(id, label, uri, this.id);
  }

  createRunProfile(label, kind, runHandler, isDefault = false, tag, supportsContinuousRun = false) {
    const profileId = `profile_${nextProfileId++}`;
    const profile = new TestRunProfile(
      this.id,
      profileId,
      label,
      kind,
      runHandler,
      isDefault,
      tag,
      supportsContinuousRun,
      () => {
        this._profiles.delete(profileId);
      }
    );
    this._profiles.set(profileId, profile);
    rpc.fireAndForget('tests.createRunProfile', {
      controllerId: this.id,
      id: profileId,
      label,
      kind,
      isDefault: Boolean(isDefault),
      tag: tag && tag.id ? tag.id : undefined,
      supportsContinuousRun: Boolean(supportsContinuousRun),
    });
    return profile;
  }

  createTestRun(request, name, persist = true) {
    const run = new TestRun(this.id, name, persist);
    rpc.fireAndForget('tests.createTestRun', {
      runId: run._id,
      controllerId: this.id,
      name,
      persist: persist !== false,
      request: request && typeof request.toJSON === 'function' ? request.toJSON() : request,
    });
    return run;
  }

  invalidateTestResults(items) {
    const ids = Array.isArray(items)
      ? items.map((i) => (i && i.id ? i.id : i))
      : items && items.id
      ? [items.id]
      : undefined;
    rpc.fireAndForget('tests.invalidateTestResults', {
      controllerId: this.id,
      testIds: ids,
    });
  }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    for (const profile of Array.from(this._profiles.values())) {
      profile.dispose();
    }
    this._profiles.clear();
    if (typeof this._onDispose === 'function') {
      this._onDispose();
      this._onDispose = null;
    }
    rpc.fireAndForget('tests.disposeController', { id: this.id });
  }
}

const tests = {
  createTestController(id, label) {
    const controller = new TestController(id, label);
    const proxyDisp = rpc.registerObjectProxy(
      'TestController',
      id,
      {
        resolveChildren: (itemId) => {
          if (typeof controller.resolveHandler === 'function') {
            const item = itemId ? _findTestItem(controller.items, itemId) : undefined;
            return controller.resolveHandler(item);
          }
          return undefined;
        },
        refreshTests: (token) => {
          if (typeof controller.refreshHandler === 'function') {
            return controller.refreshHandler(token);
          }
          return undefined;
        },
        runTests: (request, token) => {
          const req = request || {};
          let profile = req.profileId ? controller._profiles.get(req.profileId) : undefined;
          const requestedKind = typeof req.kind === 'number' ? req.kind : undefined;
          if (!profile && requestedKind !== undefined) {
            for (const p of controller._profiles.values()) {
              if (p.kind === requestedKind && p.isDefault) {
                profile = p;
                break;
              }
            }
          }
          if (!profile && requestedKind !== undefined) {
            for (const p of controller._profiles.values()) {
              if (p.kind === requestedKind) {
                profile = p;
                break;
              }
            }
          }
          if (!profile) {
            for (const p of controller._profiles.values()) {
              if (p.isDefault) {
                profile = p;
                break;
              }
            }
          }
          if (!profile) {
            profile = controller._profiles.values().next().value;
          }
          if (profile && typeof profile.runHandler === 'function') {
            return profile.runHandler(req, token);
          }
          return undefined;
        },
        cancelTestRun: (runId) => {
          const targetId = typeof runId === 'string' ? runId : (runId && runId.runId);
          const run = targetId ? _activeTestRuns.get(targetId) : undefined;
          if (run && !run._ended && run._controllerId === id) {
            run._cts.cancel();
            return { cancelled: true, runId: targetId };
          }
          return { cancelled: false, runId: targetId || null };
        },
        loadDetailedCoverage: (testRun, fileCoverage, token) => {
          for (const p of controller._profiles.values()) {
            if (typeof p.loadDetailedCoverage === 'function') {
              return p.loadDetailedCoverage(testRun, fileCoverage, token);
            }
          }
          return [];
        },
      },
      ['resolveChildren', 'refreshTests', 'runTests', 'cancelTestRun', 'loadDetailedCoverage'],
      { selector: id, id, label }
    );

    rpc.fireAndForget('tests.createController', { id, label });
    controller._onDispose = () => {
      proxyDisp.dispose();
    };
    return controller;
  },
};

module.exports = {
  tests,
  TestRunProfileKind,
  TestMessage,
  TestTag,
  TestRunRequest,
  TestItem,
  TestItemCollection,
  TestRun,
  TestRunProfile,
  TestController,
  TestCoverageCount,
  FileCoverage,
  StatementCoverage,
  BranchCoverage,
  DeclarationCoverage,
};
