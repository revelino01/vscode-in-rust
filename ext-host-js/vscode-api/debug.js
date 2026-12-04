// vscode.debug API implementation

const rpc = require('../rpc-bridge');
const { Disposable, Uri, EventEmitter } = require('./types');

const DebugConsoleMode = {
  Separate: 0,
  MergeWithParent: 1,
};

const DebugConfigurationProviderTriggerKind = {
  Initial: 1,
  Dynamic: 2,
};

const DataBreakpointAccessType = {
  Read: 'read',
  Write: 'write',
  ReadWrite: 'readWrite',
};

let nextBreakpointId = 1;
let nextDebugConfigId = 1;
let nextDebugAdapterId = 1;
let nextInlineAdapterId = 1;

const _inlineAdapters = new Map(); // adapterId -> { implementation, disposable }
const _trackerFactories = new Map(); // id -> { debugType, factory }
const _activeTrackers = new Map(); // sessionId -> tracker[]
const _sessionCache = new Map(); // sessionId -> wrapped DebugSession

function _uriToString(uri) {
  if (!uri) return undefined;
  return typeof uri.toString === 'function' ? uri.toString() : String(uri);
}

class Breakpoint {
  constructor(enabled = true, condition, hitCondition, logMessage) {
    this.id = `bp_${nextBreakpointId++}`;
    this.enabled = enabled !== false;
    this.condition = condition;
    this.hitCondition = hitCondition;
    this.logMessage = logMessage;
  }
}

class SourceBreakpoint extends Breakpoint {
  constructor(location, enabled = true, condition, hitCondition, logMessage) {
    super(enabled, condition, hitCondition, logMessage);
    this.location = location;
  }

  toJSON() {
    let loc = null;
    if (this.location) {
      const uri = this.location.uri ? _uriToString(this.location.uri) : undefined;
      const range = this.location.range
        ? {
            start: {
              line: this.location.range.start ? this.location.range.start.line : 0,
              character: this.location.range.start ? this.location.range.start.character : 0,
            },
            end: {
              line: this.location.range.end ? this.location.range.end.line : 0,
              character: this.location.range.end ? this.location.range.end.character : 0,
            },
          }
        : undefined;
      loc = { uri, range };
    }
    return {
      id: this.id,
      kind: 'source',
      enabled: this.enabled,
      condition: this.condition,
      hitCondition: this.hitCondition,
      logMessage: this.logMessage,
      location: loc,
    };
  }
}

class FunctionBreakpoint extends Breakpoint {
  constructor(functionName, enabled = true, condition, hitCondition, logMessage) {
    super(enabled, condition, hitCondition, logMessage);
    this.functionName = functionName;
  }

  toJSON() {
    return {
      id: this.id,
      kind: 'function',
      enabled: this.enabled,
      condition: this.condition,
      hitCondition: this.hitCondition,
      logMessage: this.logMessage,
      functionName: this.functionName,
    };
  }
}

class DataBreakpoint extends Breakpoint {
  constructor(label, dataId, canPersist = false, accessTypes, accessType, enabled = true, condition, hitCondition, logMessage) {
    super(enabled, condition, hitCondition, logMessage);
    this.label = String(label ?? '');
    this.dataId = String(dataId ?? '');
    this.canPersist = Boolean(canPersist);
    this.accessTypes = Array.isArray(accessTypes) ? accessTypes.slice() : undefined;
    this.accessType = accessType;
  }

  toJSON() {
    return {
      id: this.id,
      kind: 'data',
      enabled: this.enabled,
      condition: this.condition,
      hitCondition: this.hitCondition,
      logMessage: this.logMessage,
      label: this.label,
      dataId: this.dataId,
      canPersist: this.canPersist,
      accessTypes: this.accessTypes,
      accessType: this.accessType,
    };
  }
}

class DebugThread {
  constructor(session, threadId) {
    this.session = session;
    this.threadId = threadId;
  }
}

class DebugStackFrame {
  constructor(session, threadId, frameId) {
    this.session = session;
    this.threadId = threadId;
    this.frameId = frameId;
  }
}

class DebugAdapterExecutable {
  constructor(command, args = [], options) {
    this.type = 'executable';
    this.command = command;
    this.args = Array.isArray(args) ? args : [];
    this.options = options;
  }
}

class DebugAdapterServer {
  constructor(port, host) {
    this.type = 'server';
    this.port = port;
    this.host = host;
  }
}

class DebugAdapterNamedPipeServer {
  constructor(path) {
    this.type = 'namedPipeServer';
    this.path = path;
  }
}

class DebugAdapterInlineImplementation {
  constructor(implementation) {
    this.type = 'inline';
    this.adapterId = `inline_dap_${nextInlineAdapterId++}`;
    this.implementation = implementation;
    let sub = null;
    if (implementation && typeof implementation.onDidSendMessage === 'function') {
      sub = implementation.onDidSendMessage((message) => {
        rpc.fireAndForget('debug.inlineAdapterMessage', {
          adapterId: this.adapterId,
          message,
        });
      });
    }
    _inlineAdapters.set(this.adapterId, { implementation, disposable: sub });
  }

  toJSON() {
    return { type: this.type, adapterId: this.adapterId };
  }
}

function wrapDebugSession(raw) {
  if (!raw || typeof raw !== 'object') return raw;
  if (typeof raw.customRequest === 'function') {
    if (raw.id) _sessionCache.set(raw.id, raw);
    return raw;
  }
  const sessionId = raw.id || `dbg_session_${Date.now()}`;
  const session = {
    id: sessionId,
    type: raw.type || '',
    name: raw.name || '',
    workspaceFolder: raw.workspaceFolder,
    configuration: raw.configuration || {},
    parentSession: raw.parentSession ? wrapDebugSession(raw.parentSession) : undefined,
    async customRequest(command, args) {
      return await rpc.call('debug.customRequest', {
        sessionId: session.id,
        command: String(command ?? ''),
        args,
      });
    },
    async getDebugProtocolBreakpoint(breakpoint) {
      const bpId = breakpoint && breakpoint.id ? breakpoint.id : String(breakpoint || '');
      return await rpc.call('debug.getDebugProtocolBreakpoint', {
        sessionId: session.id,
        breakpointId: bpId,
      });
    },
  };
  _sessionCache.set(sessionId, session);
  return session;
}

const trackedBreakpoints = [];
let activeSession = undefined;
let _activeStackItem = undefined;

const _onDidStartDebugSession = new EventEmitter();
const _onDidTerminateDebugSession = new EventEmitter();
const _onDidChangeActiveDebugSession = new EventEmitter();
const _onDidReceiveDebugSessionCustomEvent = new EventEmitter();
const _onDidChangeBreakpoints = new EventEmitter();
const _onDidChangeActiveStackItem = new EventEmitter();

const activeDebugConsole = {
  append(value) {
    rpc.fireAndForget('debug.appendConsole', {
      value: value !== undefined && value !== null ? String(value) : '',
      newLine: false,
    });
  },
  appendLine(value) {
    rpc.fireAndForget('debug.appendConsole', {
      value: value !== undefined && value !== null ? String(value) : '',
      newLine: true,
    });
  },
};

const debug = {
  get activeDebugSession() {
    return activeSession;
  },

  get activeStackItem() {
    return _activeStackItem;
  },

  get activeDebugConsole() {
    return activeDebugConsole;
  },

  get breakpoints() {
    return trackedBreakpoints.slice();
  },

  async startDebugging(folder, nameOrConfiguration, parentSessionOrOptions) {
    const res = await rpc.call('debug.startDebugging', {
      folder: folder && folder.uri ? { name: folder.name, uri: _uriToString(folder.uri) } : folder,
      nameOrConfiguration,
      options: parentSessionOrOptions,
    });
    if (res && res.session) {
      activeSession = wrapDebugSession(res.session);
    }
    return res !== null ? Boolean(res.started !== false) : true;
  },

  async stopDebugging(session) {
    const sessionId = session && session.id ? session.id : activeSession && activeSession.id;
    const res = await rpc.call('debug.stopDebugging', {
      sessionId: sessionId || null,
    });
    if (!session || (activeSession && activeSession.id === session.id)) {
      activeSession = undefined;
    }
    if (sessionId) {
      _activeTrackers.delete(sessionId);
      _sessionCache.delete(sessionId);
    }
    return res;
  },

  registerDebugConfigurationProvider(
    debugType,
    provider,
    triggerKind = DebugConfigurationProviderTriggerKind.Initial
  ) {
    const id = `debug_cfg_${nextDebugConfigId++}`;
    const proxyDisp = rpc.registerObjectProxy(
      'DebugConfiguration',
      id,
      provider,
      [
        'provideDebugConfigurations',
        'resolveDebugConfiguration',
        'resolveDebugConfigurationWithSubstitutedVariables',
      ],
      { selector: debugType, debugType, triggerKind }
    );
    rpc.fireAndForget('debug.registerConfigurationProvider', {
      id,
      debugType,
      triggerKind,
    });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('debug.unregisterConfigurationProvider', { id, debugType });
    });
  },

  registerDebugAdapterDescriptorFactory(debugType, factory) {
    const id = `debug_adapter_${nextDebugAdapterId++}`;
    const proxyDisp = rpc.registerObjectProxy(
      'DebugAdapterFactory',
      id,
      factory,
      ['createDebugAdapterDescriptor'],
      { selector: debugType, debugType }
    );
    rpc.fireAndForget('debug.registerAdapterDescriptorFactory', {
      id,
      debugType,
    });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('debug.unregisterAdapterDescriptorFactory', { id, debugType });
    });
  },

  registerDebugAdapterTrackerFactory(debugType, factory) {
    const id = `debug_tracker_${nextDebugAdapterId++}`;
    _trackerFactories.set(id, { debugType: String(debugType || '*'), factory });
    const proxyDisp = rpc.registerObjectProxy(
      'DebugAdapterTrackerFactory',
      id,
      factory,
      ['createDebugAdapterTracker'],
      { selector: debugType, debugType }
    );
    rpc.fireAndForget('debug.registerAdapterTrackerFactory', {
      id,
      debugType,
      hasFactory: Boolean(factory),
    });
    return new Disposable(() => {
      _trackerFactories.delete(id);
      proxyDisp.dispose();
      rpc.fireAndForget('debug.unregisterAdapterTrackerFactory', { id, debugType });
    });
  },

  addBreakpoints(breakpoints) {
    const added = [];
    for (const bp of breakpoints || []) {
      if (!bp) continue;
      if (!trackedBreakpoints.some((existing) => existing.id === bp.id)) {
        trackedBreakpoints.push(bp);
        added.push(bp);
      }
    }
    if (added.length > 0) {
      rpc.fireAndForget('debug.addBreakpoints', { breakpoints: added });
      _onDidChangeBreakpoints.fire({ added, removed: [], changed: [] });
    }
  },

  removeBreakpoints(breakpoints) {
    const ids = [];
    const removed = [];
    for (const bp of breakpoints || []) {
      if (!bp || !bp.id) continue;
      const idx = trackedBreakpoints.findIndex((existing) => existing.id === bp.id);
      if (idx !== -1) {
        const [item] = trackedBreakpoints.splice(idx, 1);
        removed.push(item);
      }
      ids.push(bp.id);
    }
    if (ids.length > 0) {
      rpc.fireAndForget('debug.removeBreakpoints', { ids });
      if (removed.length > 0) {
        _onDidChangeBreakpoints.fire({ added: [], removed, changed: [] });
      }
    }
  },

  asDebugSourceUri(source, session) {
    if (source && source.path) {
      return Uri.file(source.path);
    }
    const ref = source && source.sourceReference ? source.sourceReference : 0;
    const sessionId = session && session.id ? session.id : 'default';
    return Uri.parse(`debug:///${sessionId}/${ref}`);
  },

  onDidStartDebugSession: _onDidStartDebugSession.event,
  onDidTerminateDebugSession: _onDidTerminateDebugSession.event,
  onDidChangeActiveDebugSession: _onDidChangeActiveDebugSession.event,
  onDidReceiveDebugSessionCustomEvent: _onDidReceiveDebugSessionCustomEvent.event,
  onDidChangeBreakpoints: _onDidChangeBreakpoints.event,
  onDidChangeActiveStackItem: _onDidChangeActiveStackItem.event,
};

async function _handleDebugRequest(method, params) {
  if (method === 'debug.createDebugAdapterTracker') {
    const session = wrapDebugSession(params.session || { id: params.sessionId, type: params.debugType });
    const debugType = params.debugType || (session && session.type) || '*';
    const created = [];
    for (const entry of _trackerFactories.values()) {
      if (entry.debugType !== '*' && entry.debugType !== debugType) continue;
      if (entry.factory && typeof entry.factory.createDebugAdapterTracker === 'function') {
        const tracker = await entry.factory.createDebugAdapterTracker(session);
        if (tracker && typeof tracker === 'object') {
          created.push(tracker);
        }
      }
    }
    if (session && session.id) {
      const existing = _activeTrackers.get(session.id) || [];
      existing.push(...created);
      _activeTrackers.set(session.id, existing);
    }
    return { created: created.length };
  }
  if (method === 'debug.trackerEvent') {
    const sessionId = params.sessionId;
    const eventName = params.event;
    const trackers = sessionId ? (_activeTrackers.get(sessionId) || []) : [];
    for (const tracker of trackers) {
      if (tracker && typeof tracker[eventName] === 'function') {
        try {
          if (eventName === 'onExit') {
            await tracker.onExit(params.code, params.signal);
          } else if (eventName === 'onWillStartSession' || eventName === 'onWillStopSession') {
            await tracker[eventName]();
          } else {
            await tracker[eventName](params.payload !== undefined ? params.payload : params.message);
          }
        } catch (err) {
          console.error(`[RustCode ExtHost] DebugAdapterTracker.${eventName} error:`, err);
        }
      }
    }
    if (eventName === 'onExit' && sessionId) {
      _activeTrackers.delete(sessionId);
    }
    return { notified: trackers.length };
  }
  if (method === 'debug.sendInlineAdapterMessage') {
    const adapterId = params.adapterId;
    const entry = adapterId ? _inlineAdapters.get(adapterId) : null;
    if (!entry || !entry.implementation) {
      return { delivered: false };
    }
    if (typeof entry.implementation.handleMessage === 'function') {
      await entry.implementation.handleMessage(params.message);
      return { delivered: true };
    }
    return { delivered: false };
  }
  if (method === 'debug.disposeInlineAdapter') {
    const adapterId = params.adapterId;
    const entry = adapterId ? _inlineAdapters.get(adapterId) : null;
    if (!entry) return { disposed: false };
    _inlineAdapters.delete(adapterId);
    if (entry.disposable && typeof entry.disposable.dispose === 'function') {
      entry.disposable.dispose();
    }
    if (entry.implementation && typeof entry.implementation.dispose === 'function') {
      entry.implementation.dispose();
    }
    return { disposed: true };
  }
  return null;
}

rpc.createEvent('debug.onDidStartDebugSession')((payload) => {
  const session = wrapDebugSession(payload);
  activeSession = session;
  _onDidStartDebugSession.fire(session);
});

rpc.createEvent('debug.onDidTerminateDebugSession')((payload) => {
  const session = wrapDebugSession(payload);
  if (session && session.id) {
    _activeTrackers.delete(session.id);
    _sessionCache.delete(session.id);
    if (activeSession && activeSession.id === session.id) {
      activeSession = undefined;
    }
  }
  _onDidTerminateDebugSession.fire(session);
});

rpc.createEvent('debug.onDidChangeActiveDebugSession')((payload) => {
  activeSession = payload ? wrapDebugSession(payload) : undefined;
  _onDidChangeActiveDebugSession.fire(activeSession);
});

rpc.createEvent('debug.onDidReceiveDebugSessionCustomEvent')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const session = payload.session ? wrapDebugSession(payload.session) : activeSession;
  _onDidReceiveDebugSessionCustomEvent.fire({
    session,
    event: payload.event,
    body: payload.body,
  });
});

rpc.createEvent('debug.onDidChangeBreakpoints')((payload) => {
  _onDidChangeBreakpoints.fire(payload || { added: [], removed: [], changed: [] });
});

rpc.createEvent('debug.onDidChangeActiveStackItem')((payload) => {
  if (!payload) {
    _activeStackItem = undefined;
  } else {
    const session = payload.session
      ? wrapDebugSession(payload.session)
      : (payload.sessionId ? _sessionCache.get(payload.sessionId) || activeSession : activeSession);
    if (typeof payload.frameId === 'number') {
      _activeStackItem = new DebugStackFrame(session, payload.threadId, payload.frameId);
    } else if (typeof payload.threadId === 'number') {
      _activeStackItem = new DebugThread(session, payload.threadId);
    } else {
      _activeStackItem = payload;
    }
  }
  _onDidChangeActiveStackItem.fire(_activeStackItem);
});

module.exports = {
  debug,
  DebugConsoleMode,
  DebugConfigurationProviderTriggerKind,
  DataBreakpointAccessType,
  Breakpoint,
  SourceBreakpoint,
  FunctionBreakpoint,
  DataBreakpoint,
  DebugThread,
  DebugStackFrame,
  DebugAdapterExecutable,
  DebugAdapterServer,
  DebugAdapterNamedPipeServer,
  DebugAdapterInlineImplementation,
  _wrapDebugSession: wrapDebugSession,
  _handleDebugRequest,
};
