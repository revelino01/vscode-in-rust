// vscode.env and vscode.extensions

const fs = require('fs');
const os = require('os');
const path = require('path');
const url = require('url');
const rpc = require('../rpc-bridge');
const {
  Uri,
  UIKind,
  EventEmitter,
  LogLevel,
  ExtensionMode,
  ExtensionKind,
  EnvironmentVariableMutatorType,
} = require('./types');

const BRIDGE_STATE_SYMBOL = Symbol.for('rustcode.rpcBridgeState');
const rootGlobal = typeof globalThis !== 'undefined'
  ? globalThis
  : (typeof global !== 'undefined' ? global : {});
const sharedState = rootGlobal[BRIDGE_STATE_SYMBOL] || {};
if (!sharedState.activatedExtensions) {
  sharedState.activatedExtensions = new Map();
}
if (!sharedState.extensionReloadCounts) {
  sharedState.extensionReloadCounts = new Map();
}
const globalDeno = typeof Deno !== 'undefined' ? Deno : null;
const hasDenoOps = Boolean(globalDeno && globalDeno.core && globalDeno.core.ops && globalDeno.core.ops.op_rpc_call);

function hasRpcTransport() {
  return rpc.isLiveStdioMode() || rpc.hasSyncTransport() || hasDenoOps;
}

function defaultShell() {
  if (typeof process === 'undefined') {
    return '/bin/sh';
  }
  if (process.platform === 'win32') {
    return (process.env && process.env.COMSPEC) || 'cmd.exe';
  }
  return (process.env && process.env.SHELL) || '/bin/bash';
}

function defaultAppRoot() {
  if (typeof process !== 'undefined' && typeof process.cwd === 'function') {
    return process.cwd();
  }
  return '.';
}

function sanitizeStorageSegment(str) {
  return String(str || 'extension').replace(/[^A-Za-z0-9._-]/g, '_');
}

function toRealUri(val) {
  if (!val) return undefined;
  if (val instanceof Uri) return val;
  if (typeof val === 'string') {
    return val.indexOf('://') !== -1 ? Uri.parse(val) : Uri.file(val);
  }
  if (typeof val === 'object' && typeof val.scheme === 'string') {
    return Uri.from(val);
  }
  return Uri.file(String(val));
}

const pidSuffix = typeof process !== 'undefined' && process.pid ? process.pid : 1;

const _onDidChangeLogLevel = new EventEmitter();
const _onDidChangeShell = new EventEmitter();
const _onDidChangeTelemetryEnabled = new EventEmitter();

let _logLevel = LogLevel.Info;
let _isTelemetryEnabled = false;
let _storageRoots = {
  globalStorageRoot: null,
  workspaceStorageRoot: null,
  logsRoot: null,
};

const env = {
  appName: 'RustCode',
  appRoot: defaultAppRoot(),
  appHost: 'desktop',
  language: 'en',
  machineId: `rustcode-machine-${pidSuffix}`,
  sessionId: `rustcode-session-${pidSuffix}`,
  shell: defaultShell(),
  uriScheme: 'rustcode',
  uiKind: UIKind.Desktop,
  isNewAppInstall: false,
  // `undefined` for local windows; `ssh-remote`, `dev-container`, ... in remote windows.
  remoteName: (typeof process !== 'undefined' && process.env && process.env.RUSTCODE_REMOTE_NAME) || undefined,
  _hydrated: false,

  get logLevel() {
    return _logLevel;
  },

  get isTelemetryEnabled() {
    return _isTelemetryEnabled;
  },

  onDidChangeLogLevel: _onDidChangeLogLevel.event,
  onDidChangeShell: _onDidChangeShell.event,
  onDidChangeTelemetryEnabled: _onDidChangeTelemetryEnabled.event,

  _hydrate(info) {
    if (!info || typeof info !== 'object') {
      return env;
    }
    const prevShell = env.shell;
    const prevLogLevel = _logLevel;
    const prevTelemetry = _isTelemetryEnabled;
    if (typeof info.appName === 'string' && info.appName) env.appName = info.appName;
    if (typeof info.appRoot === 'string' && info.appRoot) env.appRoot = info.appRoot;
    if (typeof info.appHost === 'string' && info.appHost) env.appHost = info.appHost;
    if (typeof info.language === 'string' && info.language) env.language = info.language;
    if (typeof info.machineId === 'string' && info.machineId) env.machineId = info.machineId;
    if (typeof info.sessionId === 'string' && info.sessionId) env.sessionId = info.sessionId;
    if (typeof info.shell === 'string' && info.shell) env.shell = info.shell;
    if (typeof info.uriScheme === 'string' && info.uriScheme) env.uriScheme = info.uriScheme;
    if (typeof info.uiKind === 'number') env.uiKind = info.uiKind;
    if (typeof info.remoteName === 'string') env.remoteName = info.remoteName || undefined;
    if (typeof info.isNewAppInstall === 'boolean') env.isNewAppInstall = info.isNewAppInstall;
    if (typeof info.isTelemetryEnabled === 'boolean') _isTelemetryEnabled = info.isTelemetryEnabled;
    if (typeof info.logLevel === 'number') _logLevel = info.logLevel;
    if (typeof info.globalStorageRoot === 'string' && info.globalStorageRoot) {
      _storageRoots.globalStorageRoot = info.globalStorageRoot;
    }
    if (typeof info.workspaceStorageRoot === 'string' && info.workspaceStorageRoot) {
      _storageRoots.workspaceStorageRoot = info.workspaceStorageRoot;
    }
    if (typeof info.logsRoot === 'string' && info.logsRoot) {
      _storageRoots.logsRoot = info.logsRoot;
    }
    env._hydrated = true;
    if (env.shell !== prevShell) {
      _onDidChangeShell.fire(env.shell);
    }
    if (_logLevel !== prevLogLevel) {
      _onDidChangeLogLevel.fire(_logLevel);
    }
    if (_isTelemetryEnabled !== prevTelemetry) {
      _onDidChangeTelemetryEnabled.fire(_isTelemetryEnabled);
    }
    return env;
  },

  async refresh() {
    const info = await rpc.call('env.getEnvironment');
    if (info && typeof info === 'object') {
      env._hydrate(info);
    }
    return env;
  },

  clipboard: {
    readText() {
      return rpc.call('env.clipboardRead');
    },
    writeText(value) {
      const text = value === undefined || value === null ? '' : String(value);
      return rpc.call('env.clipboardWrite', { value: text });
    },
  },

  openExternal(uri) {
    if (!uri) {
      return Promise.resolve(false);
    }
    const uriStr = typeof uri === 'string'
      ? uri
      : (typeof uri.toString === 'function' ? uri.toString() : String(uri));
    if (!uriStr) {
      return Promise.resolve(false);
    }
    return rpc.call('env.openExternal', { uri: uriStr });
  },

  async asExternalUri(target) {
    const targetUri = toRealUri(target);
    if (!targetUri) {
      throw new Error('asExternalUri requires a valid Uri');
    }
    const res = await rpc.call('env.asExternalUri', { uri: targetUri.toString() });
    if (typeof res === 'string' && res) {
      return Uri.parse(res);
    }
    if (res && typeof res === 'object') {
      if (typeof res.uri === 'string' && res.uri) {
        return Uri.parse(res.uri);
      }
      if (typeof res.scheme === 'string') {
        return Uri.from(res);
      }
    }
    return targetUri;
  },

  createTelemetryLogger(sender, options = {}) {
    const opts = options && typeof options === 'object' ? options : {};
    const ignoreBuiltInCommonProperties = Boolean(opts.ignoreBuiltInCommonProperties);
    const ignoreUnhandledErrors = Boolean(opts.ignoreUnhandledErrors);
    const enableStatesEmitter = new EventEmitter();
    let disposed = false;

    const enrichData = (data) => {
      if (ignoreBuiltInCommonProperties) {
        return data;
      }
      const common = {
        'common.os': process.platform,
        'common.nodeArch': process.arch,
        'common.vscodeversion': '1.100.0',
        'common.uikind': env.uiKind === UIKind.Web ? 'web' : 'desktop',
      };
      if (data && typeof data === 'object' && !Array.isArray(data)) {
        return { ...common, ...data };
      }
      return data === undefined ? common : data;
    };

    const logger = {
      get isUsageEnabled() {
        return !disposed && Boolean(_isTelemetryEnabled);
      },
      get isErrorsEnabled() {
        return !disposed && Boolean(_isTelemetryEnabled);
      },
      get ignoreUnhandledErrors() {
        return ignoreUnhandledErrors;
      },
      onDidChangeEnableStates: enableStatesEmitter.event,
      logUsage(eventName, data) {
        if (disposed || !_isTelemetryEnabled || !sender || typeof sender.sendEventData !== 'function') {
          return;
        }
        sender.sendEventData(String(eventName), enrichData(data));
      },
      logError(eventNameOrError, data) {
        if (disposed || !_isTelemetryEnabled || !sender) {
          return;
        }
        if (typeof eventNameOrError === 'string') {
          if (typeof sender.sendEventData === 'function') {
            sender.sendEventData(eventNameOrError, enrichData(data));
          }
        } else if (typeof sender.sendErrorData === 'function') {
          sender.sendErrorData(eventNameOrError, enrichData(data));
        }
      },
      dispose() {
        if (disposed) {
          return;
        }
        disposed = true;
        if (telemetrySub && typeof telemetrySub.dispose === 'function') {
          telemetrySub.dispose();
        }
        enableStatesEmitter.dispose();
        if (sender && typeof sender.flush === 'function') {
          try {
            Promise.resolve(sender.flush()).catch(() => {});
          } catch (_) {
            // Swallow telemetry flush errors during extension teardown.
          }
        }
      },
    };

    const telemetrySub = _onDidChangeTelemetryEnabled.event(() => {
      if (!disposed) {
        enableStatesEmitter.fire(logger);
      }
    });

    return logger;
  },
};

function createMemento(extensionId, scope, initialValues) {
  const extId = String(extensionId || 'default-extension');
  const scopeName = scope === 'workspace' ? 'workspace' : 'global';
  const store = new Map();
  let keysForSync = [];

  if (initialValues && typeof initialValues === 'object' && !Array.isArray(initialValues)) {
    for (const [k, v] of Object.entries(initialValues)) {
      if (v !== undefined) {
        store.set(k, v);
      }
    }
  }

  const memento = {
    keys() {
      return Array.from(store.keys());
    },
    get(key, defaultValue) {
      return store.has(key) ? store.get(key) : defaultValue;
    },
    async update(key, value) {
      const k = String(key);
      if (value === undefined) {
        store.delete(k);
      } else {
        store.set(k, value);
      }
      try {
        await rpc.call('storage.updateState', {
          extensionId: extId,
          scope: scopeName,
          key: k,
          value: value === undefined ? null : value,
          delete: value === undefined,
        });
      } catch (err) {
        if (err && err.code === 'ERR_RPC_CLOSED') {
          return;
        }
        throw err;
      }
    },
    setKeysForSync(keys) {
      keysForSync = Array.isArray(keys) ? keys.map(String) : [];
      rpc.fireAndForget('storage.setKeysForSync', {
        extensionId: extId,
        keys: keysForSync,
      });
    },
    _hydrate(data) {
      if (!data || typeof data !== 'object' || Array.isArray(data)) {
        return;
      }
      store.clear();
      for (const [k, v] of Object.entries(data)) {
        if (v !== undefined) {
          store.set(k, v);
        }
      }
    },
    _getKeysForSync() {
      return keysForSync.slice();
    },
  };

  return memento;
}

function serializeDescription(desc) {
  if (desc === undefined || desc === null) return undefined;
  if (typeof desc === 'string') return desc;
  if (typeof desc === 'object' && typeof desc.value === 'string') return desc.value;
  return String(desc);
}

function createEnvironmentVariableCollection(extensionId, scopeKey = null, parentSync = null) {
  const extId = String(extensionId || 'default-extension');
  const map = new Map();
  const scopedCollections = new Map();
  let _persistent = true;
  let _description = undefined;

  const syncToHost = () => {
    const mutators = [];
    for (const [variable, entry] of map.entries()) {
      mutators.push({
        variable,
        type: entry.type,
        value: entry.value,
        options: entry.options || { applyAtProcessCreation: true, applyAtShellIntegration: false },
      });
    }
    rpc.fireAndForget('env.updateEnvironmentVariables', {
      extensionId: extId,
      scope: scopeKey,
      persistent: _persistent,
      description: serializeDescription(_description),
      mutators,
    });
    if (typeof parentSync === 'function') {
      parentSync();
    }
  };

  const normalizeOptions = (options) => {
    if (!options || typeof options !== 'object') {
      return { applyAtProcessCreation: true, applyAtShellIntegration: false };
    }
    return {
      applyAtProcessCreation: options.applyAtProcessCreation !== false,
      applyAtShellIntegration: Boolean(options.applyAtShellIntegration),
    };
  };

  const collection = {
    get persistent() {
      return _persistent;
    },
    set persistent(val) {
      _persistent = Boolean(val);
      syncToHost();
    },
    get description() {
      return _description;
    },
    set description(val) {
      _description = val;
      syncToHost();
    },
    replace(variable, value, options) {
      map.set(String(variable), {
        type: EnvironmentVariableMutatorType.Replace,
        value: String(value ?? ''),
        options: normalizeOptions(options),
      });
      syncToHost();
    },
    append(variable, value, options) {
      map.set(String(variable), {
        type: EnvironmentVariableMutatorType.Append,
        value: String(value ?? ''),
        options: normalizeOptions(options),
      });
      syncToHost();
    },
    prepend(variable, value, options) {
      map.set(String(variable), {
        type: EnvironmentVariableMutatorType.Prepend,
        value: String(value ?? ''),
        options: normalizeOptions(options),
      });
      syncToHost();
    },
    get(variable) {
      return map.get(String(variable));
    },
    forEach(cb, thisArg) {
      for (const [k, v] of map.entries()) {
        cb.call(thisArg, k, v, collection);
      }
    },
    delete(variable) {
      const removed = map.delete(String(variable));
      if (removed) {
        syncToHost();
      }
    },
    clear() {
      map.clear();
      syncToHost();
    },
    [Symbol.iterator]() {
      return map.entries();
    },
  };

  if (scopeKey === null) {
    collection.getScoped = function getScoped(scope) {
      let key = 'default';
      if (scope && typeof scope === 'object' && scope.workspaceFolder && scope.workspaceFolder.uri) {
        key = scope.workspaceFolder.uri.toString();
      } else if (typeof scope === 'string' && scope) {
        key = scope;
      }
      let scoped = scopedCollections.get(key);
      if (!scoped) {
        scoped = createEnvironmentVariableCollection(extId, key);
        scopedCollections.set(key, scoped);
      }
      return scoped;
    };
  }

  return collection;
}

function createSecretStorage(extensionId) {
  const extId = String(extensionId || 'default-extension');
  const localCache = new Map();
  const emitter = new EventEmitter();

  return {
    onDidChange: emitter.event,
    async get(key) {
      if (hasRpcTransport()) {
        try {
          const res = await rpc.call('secrets.get', { extensionId: extId, key: String(key) });
          return res && res.value !== undefined && res.value !== null ? res.value : undefined;
        } catch (_) {}
      }
      return localCache.has(key) ? localCache.get(key) : undefined;
    },
    async store(key, value) {
      const k = String(key);
      const v = String(value);
      localCache.set(k, v);
      if (hasRpcTransport()) {
        await rpc.call('secrets.store', { extensionId: extId, key: k, value: v });
      }
      emitter.fire({ key: k });
    },
    async delete(key) {
      const k = String(key);
      localCache.delete(k);
      if (hasRpcTransport()) {
        await rpc.call('secrets.delete', { extensionId: extId, key: k });
      }
      emitter.fire({ key: k });
    },
  };
}

function resolveIsolatedStorageUris(extId, hostParams = {}) {
  const safeId = sanitizeStorageSegment(extId);
  const envGlobalRoot =
    _storageRoots.globalStorageRoot ||
    (typeof process !== 'undefined' && process.env && process.env.RUSTCODE_GLOBAL_STORAGE_DIR) ||
    path.join(os.tmpdir(), 'rustcode-user-data', 'globalStorage');
  const envWorkspaceRoot =
    _storageRoots.workspaceStorageRoot ||
    (typeof process !== 'undefined' && process.env && process.env.RUSTCODE_WORKSPACE_STORAGE_DIR) ||
    path.join(os.tmpdir(), 'rustcode-user-data', 'workspaceStorage', 'default');
  const envLogsRoot =
    _storageRoots.logsRoot ||
    (typeof process !== 'undefined' && process.env && process.env.RUSTCODE_LOGS_DIR) ||
    path.join(os.tmpdir(), 'rustcode-user-data', 'logs');

  const globalStorageUri =
    toRealUri(hostParams.globalStorageUri || hostParams.globalStoragePath) ||
    Uri.file(path.join(envGlobalRoot, safeId));
  const storageUri =
    toRealUri(hostParams.storageUri || hostParams.storagePath) ||
    Uri.file(path.join(envWorkspaceRoot, safeId));
  const logUri =
    toRealUri(hostParams.logUri || hostParams.logPath) ||
    Uri.file(path.join(envLogsRoot, safeId));

  return { storageUri, globalStorageUri, logUri };
}

function createExtensionContext(ext, hostParams = {}) {
  const extId = ext.id || (ext.packageJSON && ext.packageJSON.name) || 'ext';
  const extPath = ext.extensionPath || '';
  const extUri = toRealUri(ext.extensionUri) || Uri.file(extPath);
  const secrets = createSecretStorage(extId);
  const { storageUri, globalStorageUri, logUri } = resolveIsolatedStorageUris(extId, hostParams);
  const globalState = createMemento(extId, 'global', hostParams.globalState);
  const workspaceState = createMemento(extId, 'workspace', hostParams.workspaceState);
  const environmentVariableCollection = createEnvironmentVariableCollection(extId);
  const extensionMode = typeof hostParams.extensionMode === 'number'
    ? hostParams.extensionMode
    : ExtensionMode.Production;

  return {
    subscriptions: [],
    extensionPath: extPath,
    extensionUri: extUri,
    extension: ext,
    extensionMode,
    asAbsolutePath(relativePath) {
      return path.resolve(extPath, relativePath || '');
    },
    globalState,
    workspaceState,
    environmentVariableCollection,
    storagePath: storageUri ? storageUri.fsPath : undefined,
    storageUri,
    globalStoragePath: globalStorageUri ? globalStorageUri.fsPath : undefined,
    globalStorageUri,
    logPath: logUri ? logUri.fsPath : undefined,
    logUri,
    secrets,
  };
}

function isPathInsideBase(basePath, targetPath) {
  const normBase = path.resolve(basePath);
  const normTarget = path.resolve(targetPath);
  const cmpBase = typeof process !== 'undefined' && process.platform === 'win32'
    ? normBase.toLowerCase()
    : normBase;
  const cmpTarget = typeof process !== 'undefined' && process.platform === 'win32'
    ? normTarget.toLowerCase()
    : normTarget;
  if (cmpTarget === cmpBase) return true;
  const sep = path.sep;
  const prefix = cmpBase.endsWith(sep) ? cmpBase : cmpBase + sep;
  return cmpTarget.startsWith(prefix);
}

function isExistingFile(filePath) {
  try {
    return fs.statSync(filePath).isFile();
  } catch (_) {
    return false;
  }
}

function resolveEntryFileCandidate(entryPath, extensionPath) {
  const candidates = [
    entryPath,
    `${entryPath}.js`,
    `${entryPath}.mjs`,
    `${entryPath}.cjs`,
    path.join(entryPath, 'index.js'),
    path.join(entryPath, 'index.mjs'),
    path.join(entryPath, 'index.cjs'),
  ];
  for (const candidate of candidates) {
    if (isExistingFile(candidate)) {
      const resolved = path.resolve(candidate);
      if (extensionPath && !isPathInsideBase(extensionPath, resolved)) {
        throw new Error(`Resolved extension entry '${resolved}' escapes extensionPath`);
      }
      return resolved;
    }
  }
  return entryPath;
}

function shouldLoadAsEsm(entryPath, packageJSON) {
  const lower = String(entryPath || '').toLowerCase();
  if (lower.endsWith('.mjs')) {
    return true;
  }
  if (lower.endsWith('.cjs')) {
    return false;
  }
  if (packageJSON && typeof packageJSON === 'object' && packageJSON.type === 'module') {
    return true;
  }
  return false;
}

async function loadExtensionModule(entryPath, extensionPath, packageJSON, reloadCount) {
  const resolvedEntry = resolveEntryFileCandidate(entryPath, extensionPath);
  const isEsm = shouldLoadAsEsm(resolvedEntry, packageJSON);
  if (isEsm) {
    const fileUrl = url.pathToFileURL(resolvedEntry).href;
    const importSpec = reloadCount > 0 ? `${fileUrl}?rustcode_reload=${reloadCount}` : fileUrl;
    const ns = await import(importSpec);
    return { mod: ns, isEsm: true, resolvedEntry };
  }
  try {
    const mod = require(resolvedEntry);
    return { mod, isEsm: false, resolvedEntry };
  } catch (err) {
    if (err && (err.code === 'ERR_REQUIRE_ESM' || err.code === 'ERR_REQUIRE_ASYNC_MODULE')) {
      let fallbackPath = resolvedEntry;
      try {
        const reqResolved = require.resolve(resolvedEntry);
        if (!extensionPath || isPathInsideBase(extensionPath, reqResolved)) {
          fallbackPath = reqResolved;
        }
      } catch (_) {}
      const fileUrl = url.pathToFileURL(fallbackPath).href;
      const importSpec = reloadCount > 0 ? `${fileUrl}?rustcode_reload=${reloadCount}` : fileUrl;
      const ns = await import(importSpec);
      return { mod: ns, isEsm: true, resolvedEntry: fallbackPath };
    }
    throw err;
  }
}

function resolveLifecycleFn(mod, fnName) {
  if (!mod || (typeof mod !== 'object' && typeof mod !== 'function')) {
    return null;
  }
  if (typeof mod[fnName] === 'function') {
    return mod[fnName].bind(mod);
  }
  if (mod.default && typeof mod.default[fnName] === 'function') {
    return mod.default[fnName].bind(mod.default);
  }
  return null;
}

async function hydrateMementoFromHost(context, extId, hostParams) {
  if (!hasRpcTransport()) {
    return;
  }
  if (!hostParams.globalState) {
    try {
      const gState = await rpc.call('storage.getState', { extensionId: extId, scope: 'global' });
      if (gState && typeof gState === 'object') {
        context.globalState._hydrate(gState);
      }
    } catch (_) {}
  }
  if (!hostParams.workspaceState) {
    try {
      const wState = await rpc.call('storage.getState', { extensionId: extId, scope: 'workspace' });
      if (wState && typeof wState === 'object') {
        context.workspaceState._hydrate(wState);
      }
    } catch (_) {}
  }
}

async function _activateLocalModule(ext, hostParams = {}) {
  const key = (ext.id || '').toLowerCase();
  const existing = key ? sharedState.activatedExtensions.get(key) : null;
  if (existing && existing.isActive) {
    ext.isActive = true;
    ext.exports = existing.exports;
    return ext.exports;
  }
  if (existing && existing.activatingPromise) {
    return await existing.activatingPromise;
  }

  const runActivation = async () => {
    const mainRel = ext.packageJSON && typeof ext.packageJSON.main === 'string'
      ? ext.packageJSON.main.trim()
      : '';
    let exportsVal = ext.exports;
    let mod = null;
    let context = null;
    let entryPath = null;
    let isEsm = false;

    if (mainRel && ext.extensionPath) {
      if (typeof rpc.installVscodeModuleHook === 'function') {
        rpc.installVscodeModuleHook();
      }
      entryPath = path.resolve(ext.extensionPath, mainRel);
      if (!isPathInsideBase(ext.extensionPath, entryPath)) {
        throw new Error(`Extension '${ext.id}' main '${mainRel}' escapes extensionPath`);
      }
      context = createExtensionContext(ext, hostParams);
      await hydrateMementoFromHost(context, ext.id, hostParams);
      const reloadCount = (key && sharedState.extensionReloadCounts.get(key)) || 0;
      const loaded = await loadExtensionModule(entryPath, ext.extensionPath, ext.packageJSON, reloadCount);
      mod = loaded.mod;
      isEsm = loaded.isEsm;
      entryPath = loaded.resolvedEntry || entryPath;
      const activateFn = resolveLifecycleFn(mod, 'activate');
      if (activateFn) {
        const t0 = Date.now();
        const activationEvent = (hostParams && hostParams.activationEvent) || '*';
        try {
          exportsVal = await activateFn(context);
          if (hasRpcTransport()) {
            rpc.fireAndForget('extHost.recordActivation', {
              extensionId: ext.id,
              activationEvent,
              durationMs: Math.max(0, Date.now() - t0),
              succeeded: true,
            });
          }
        } catch (actErr) {
          if (hasRpcTransport()) {
            rpc.fireAndForget('extHost.recordActivation', {
              extensionId: ext.id,
              activationEvent,
              durationMs: Math.max(0, Date.now() - t0),
              succeeded: false,
              error: String((actErr && actErr.message) || actErr),
            });
          }
          throw actErr;
        }
      }
    }

    ext.isActive = true;
    ext.exports = exportsVal;
    if (key) {
      sharedState.activatedExtensions.set(key, {
        id: ext.id,
        ext,
        isActive: true,
        exports: exportsVal,
        context,
        module: mod,
        entryPath,
        isEsm,
      });
    }
    return exportsVal;
  };

  const activatingPromise = runActivation();
  if (key) {
    sharedState.activatedExtensions.set(key, {
      id: ext.id,
      ext,
      isActive: false,
      exports: undefined,
      activatingPromise,
    });
  }
  try {
    return await activatingPromise;
  } catch (err) {
    if (key) {
      sharedState.activatedExtensions.delete(key);
    }
    throw err;
  }
}

async function _deactivateExtension(extensionId, options = {}) {
  const targetId = String(extensionId || '');
  const key = targetId.toLowerCase();
  const entry = key ? sharedState.activatedExtensions.get(key) : null;
  if (!entry) {
    return { deactivated: false, id: targetId, hadDeactivate: false, timedOut: false };
  }

  // Wait briefly if currently activating
  if (!entry.isActive && entry.activatingPromise) {
    try {
      await entry.activatingPromise;
    } catch (_) {}
  }

  const activeEntry = sharedState.activatedExtensions.get(key) || entry;
  const timeoutMs = typeof options.timeoutMs === 'number' && options.timeoutMs > 0
    ? options.timeoutMs
    : 5000;
  let hadDeactivate = false;
  let timedOut = false;
  let error = null;

  const deactivateFn = resolveLifecycleFn(activeEntry.module, 'deactivate');
  if (deactivateFn) {
    hadDeactivate = true;
    let timer = null;
    try {
      // Catch rejections inside `work` so late rejections after timeout never cause unhandledRejection.
      const work = Promise.resolve()
        .then(() => deactivateFn())
        .then(
          () => ({ ok: true, timedOut: false }),
          (err) => ({ ok: false, timedOut: false, err })
        );
      const timeoutPromise = new Promise((resolve) => {
        timer = setTimeout(() => {
          timedOut = true;
          resolve({ ok: true, timedOut: true });
        }, timeoutMs);
      });
      const outcome = await Promise.race([work, timeoutPromise]);
      if (outcome && !outcome.timedOut && !outcome.ok) {
        error = String((outcome.err && outcome.err.message) || outcome.err);
      }
    } catch (err) {
      error = String((err && err.message) || err);
    } finally {
      if (timer) {
        clearTimeout(timer);
      }
    }
  }

  // Dispose subscriptions in reverse order
  if (activeEntry.context && Array.isArray(activeEntry.context.subscriptions)) {
    const subs = activeEntry.context.subscriptions.splice(0).reverse();
    for (const sub of subs) {
      if (sub && typeof sub.dispose === 'function') {
        try {
          sub.dispose();
        } catch (_) {}
      }
    }
  }

  if (activeEntry.ext) {
    activeEntry.ext.isActive = false;
    activeEntry.ext.exports = undefined;
  }
  const listed = extensions.getExtension(activeEntry.id || targetId);
  if (listed) {
    listed.isActive = false;
    listed.exports = undefined;
  }

  // Clear CJS require cache for reload cleanly; bump reload counter for ESM cache busting
  if (activeEntry.entryPath && !activeEntry.isEsm && typeof require !== 'undefined' && require.cache) {
    try {
      const resolved = require.resolve(activeEntry.entryPath);
      delete require.cache[resolved];
    } catch (_) {}
  }
  const prevReload = sharedState.extensionReloadCounts.get(key) || 0;
  sharedState.extensionReloadCounts.set(key, prevReload + 1);
  sharedState.activatedExtensions.delete(key);

  if (hasRpcTransport()) {
    rpc.fireAndForget('extHost.recordDeactivation', {
      extensionId: activeEntry.id || targetId,
      reason: options.reason || 'deactivate',
      timedOut,
      error,
    });
  }

  return {
    deactivated: true,
    id: activeEntry.id || targetId,
    hadDeactivate,
    timedOut,
    error,
  };
}

async function _deactivateAllExtensions(options = {}) {
  const keys = Array.from(sharedState.activatedExtensions.keys());
  const results = await Promise.all(
    keys.map((k) => {
      const entry = sharedState.activatedExtensions.get(k);
      const id = (entry && entry.id) || k;
      return _deactivateExtension(id, options);
    })
  );
  return {
    deactivated: results,
    count: results.filter((r) => r && r.deactivated).length,
  };
}

function resolveExtensionKind(raw) {
  if (typeof raw.extensionKind === 'number') {
    return raw.extensionKind;
  }
  const pkgKind = raw.packageJSON && raw.packageJSON.extensionKind;
  if (Array.isArray(pkgKind) && pkgKind.length > 0) {
    const first = String(pkgKind[0]).toLowerCase();
    return first === 'workspace' ? ExtensionKind.Workspace : ExtensionKind.UI;
  }
  if (typeof pkgKind === 'string') {
    return pkgKind.toLowerCase() === 'workspace' ? ExtensionKind.Workspace : ExtensionKind.UI;
  }
  return ExtensionKind.UI;
}

function registerPackageConfigDefaults(pkg) {
  if (!pkg || typeof pkg !== 'object') {
    return;
  }
  try {
    const ws = require('./workspace');
    if (typeof ws._registerExtensionConfigDefaults === 'function') {
      ws._registerExtensionConfigDefaults(pkg);
    }
  } catch (_) {}
}

function mergeDiskPackageJson(extensionPath, rpcPkg) {
  const base = rpcPkg && typeof rpcPkg === 'object' ? rpcPkg : {};
  if (!extensionPath || typeof extensionPath !== 'string') {
    return base;
  }
  try {
    const pkgPath = path.join(extensionPath, 'package.json');
    if (fs.existsSync(pkgPath)) {
      const rawText = fs.readFileSync(pkgPath, 'utf8').replace(/^\uFEFF/, '');
      const diskPkg = JSON.parse(rawText);
      if (diskPkg && typeof diskPkg === 'object' && !Array.isArray(diskPkg)) {
        return { ...diskPkg, ...base };
      }
    }
  } catch (_) {}
  return base;
}

function normalizeExtension(raw) {
  if (!raw || typeof raw !== 'object') {
    return null;
  }
  const extensionPath = typeof raw.extensionPath === 'string' ? raw.extensionPath : '';
  const extensionUri = raw.extensionUri
    ? toRealUri(raw.extensionUri)
    : Uri.file(extensionPath);
  const id = raw.id || '';
  const cached = id ? sharedState.activatedExtensions.get(id.toLowerCase()) : null;
  const packageJSON = mergeDiskPackageJson(extensionPath, raw.packageJSON);
  registerPackageConfigDefaults(packageJSON);
  const ext = {
    id,
    extensionUri,
    extensionPath,
    isActive: Boolean(raw.isActive || (cached && cached.isActive)),
    packageJSON,
    extensionKind: resolveExtensionKind(raw),
    exports: cached && cached.isActive ? cached.exports : raw.exports,
    async activate() {
      const entry = ext.id ? sharedState.activatedExtensions.get(ext.id.toLowerCase()) : null;
      if (entry && entry.isActive) {
        ext.isActive = true;
        ext.exports = entry.exports;
        return ext.exports;
      }
      if (!ext.isActive && hasRpcTransport()) {
        const res = await rpc.call('extensions.activate', { id: ext.id });
        if (res && res.activated === false) {
          ext.isActive = false;
          return undefined;
        }
        if (res && res.activated) {
          ext.isActive = true;
          if (res.exports !== undefined) {
            ext.exports = res.exports;
          }
        }
      }
      return await _activateLocalModule(ext);
    },
  };
  return ext;
}

const onDidChangeExtensions = rpc.createEvent('extensions.onDidChange');

const extensions = {
  all: [],
  onDidChange: onDidChangeExtensions,
  _setAll(list) {
    if (!Array.isArray(list)) {
      this.all = [];
      return this.all;
    }
    this.all = list.map(normalizeExtension).filter(Boolean);
    return this.all;
  },
  async refresh() {
    const list = await rpc.call('extensions.getAll');
    if (Array.isArray(list)) {
      this._setAll(list);
    }
    return this.all;
  },
  getExtension(extensionId) {
    if (typeof extensionId !== 'string' || !extensionId) {
      return undefined;
    }
    const target = extensionId.toLowerCase();
    return (
      this.all.find(e => typeof e.id === 'string' && e.id.toLowerCase() === target) ||
      this.all.find(
        e => e.packageJSON && typeof e.packageJSON.name === 'string' && e.packageJSON.name.toLowerCase() === target
      )
    );
  },
};

async function _activateExtensionFromHost(params) {
  if (!env._hydrated && (rpc.isLiveStdioMode() || hasDenoOps)) {
    try {
      await env.refresh();
    } catch (_) {}
  }
  if (extensions.all.length === 0 && (rpc.isLiveStdioMode() || hasDenoOps)) {
    try {
      await extensions.refresh();
    } catch (_) {}
  }
  const targetId = params && (params.id || params.extensionId);
  let ext = targetId ? extensions.getExtension(targetId) : undefined;
  if (!ext && params && typeof params === 'object') {
    ext = normalizeExtension({
      id: targetId,
      extensionPath: params.extensionPath || '',
      extensionUri: params.extensionUri,
      packageJSON: params.packageJSON || {},
      extensionKind: params.extensionKind,
      isActive: false,
    });
    if (ext) {
      extensions.all.push(ext);
    }
  } else if (ext && params && typeof params === 'object') {
    if (params.extensionPath && !ext.extensionPath) {
      ext.extensionPath = params.extensionPath;
      ext.extensionUri = toRealUri(params.extensionUri) || Uri.file(params.extensionPath);
    }
    if (params.packageJSON && Object.keys(ext.packageJSON || {}).length === 0) {
      ext.packageJSON = params.packageJSON;
    }
  }
  if (ext && ext.packageJSON) {
    registerPackageConfigDefaults(ext.packageJSON);
  }
  if (!ext) {
    const err = new Error(`Extension not found: ${targetId}`);
    err.code = 'NOT_FOUND';
    throw err;
  }
  await _activateLocalModule(ext, params || {});
  return { activated: true, id: ext.id };
}

if (rpc.hasSyncTransport()) {
  const initialEnv = rpc.callSync('env.getEnvironment');
  if (initialEnv && typeof initialEnv === 'object') {
    env._hydrate(initialEnv);
  }
  const initialExtensions = rpc.callSync('extensions.getAll');
  if (Array.isArray(initialExtensions)) {
    extensions._setAll(initialExtensions);
  }
}

rpc.createEvent('env.onDidChangeEnvironment')((payload) => {
  env._hydrate(payload);
});

rpc.createEvent('env.onDidChangeLogLevel')((payload) => {
  const next = typeof payload === 'number'
    ? payload
    : (payload && typeof payload.logLevel === 'number' ? payload.logLevel : undefined);
  if (next !== undefined && next !== _logLevel) {
    _logLevel = next;
    _onDidChangeLogLevel.fire(_logLevel);
  }
});

rpc.createEvent('env.onDidChangeShell')((payload) => {
  const next = typeof payload === 'string'
    ? payload
    : (payload && typeof payload.shell === 'string' ? payload.shell : undefined);
  if (next && next !== env.shell) {
    env.shell = next;
    _onDidChangeShell.fire(env.shell);
  }
});

onDidChangeExtensions((payload) => {
  if (Array.isArray(payload)) {
    extensions._setAll(payload);
  } else if (payload && Array.isArray(payload.extensions)) {
    extensions._setAll(payload.extensions);
  }
});

if (typeof rpc.registerInitHook === 'function') {
  rpc.registerInitHook(async () => {
    try {
      await env.refresh();
    } catch (_) {}
    try {
      await extensions.refresh();
    } catch (_) {}
  });
}

module.exports = {
  env,
  extensions,
  _activateExtensionFromHost,
  _deactivateExtension,
  _deactivateAllExtensions,
  _createExtensionContext: createExtensionContext,
  _createMemento: createMemento,
  _createEnvironmentVariableCollection: createEnvironmentVariableCollection,
};
