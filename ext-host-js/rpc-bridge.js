// MessagePack / JSON RPC bridge between the Extension Host JavaScript runtime and RustCore.

const {
  Uri,
  Position,
  Range,
  CancellationTokenSource,
  CallHierarchyItem,
  TypeHierarchyItem,
  Color,
  DataTransfer,
} = require('./vscode-api/types');

const globalDeno = typeof Deno !== 'undefined' ? Deno : null;
const ops = (globalDeno && globalDeno.core && globalDeno.core.ops) || {};
const nodeUtil = typeof require === 'function'
  ? (() => {
    try {
      return require('util');
    } catch (_) {
      return null;
    }
  })()
  : null;

const MAX_HEADER_BYTES = 64 * 1024;
const MAX_RPC_FRAME_BYTES = 64 * 1024 * 1024;
const BRIDGE_STATE_SYMBOL = Symbol.for('rustcode.rpcBridgeState');
const rootGlobal = typeof globalThis !== 'undefined'
  ? globalThis
  : (typeof global !== 'undefined' ? global : {});
const bridgeState = rootGlobal[BRIDGE_STATE_SYMBOL] || (rootGlobal[BRIDGE_STATE_SYMBOL] = {
  syncHandler: null,
  stdioTransport: null,
  nextId: 1,
  objectProxies: new Map(),
  eventSubscribers: new Map(),
  customDocuments: new Map(),
  treeElements: new Map(),
  treeElementReverse: new Map(),
  commandHandlers: new Map(),
  nextCommandToken: 1,
  inputValidators: new Map(),
  activatedExtensions: new Map(),
  extensionReloadCounts: new Map(),
  cancellationSources: new Map(),
  initHooks: [],
  moduleHookInstalled: false,
  esmHookInstalled: false,
});
if (!bridgeState.treeElementReverse) bridgeState.treeElementReverse = new Map();
if (!bridgeState.nextCommandToken) bridgeState.nextCommandToken = 1;
if (!bridgeState.inputValidators) bridgeState.inputValidators = new Map();
if (!bridgeState.activatedExtensions) bridgeState.activatedExtensions = new Map();
if (!bridgeState.extensionReloadCounts) bridgeState.extensionReloadCounts = new Map();
if (!bridgeState.cancellationSources) bridgeState.cancellationSources = new Map();
if (!bridgeState.initHooks) bridgeState.initHooks = [];

function createRpcError(errPayload) {
  if (!errPayload) {
    return new Error('RPC error');
  }
  if (typeof errPayload === 'string') {
    const sepIdx = errPayload.indexOf(': ');
    if (sepIdx > 0) {
      const prefix = errPayload.slice(0, sepIdx);
      let isCode = true;
      for (let i = 0; i < prefix.length; i++) {
        const ch = prefix.charCodeAt(i);
        const ok = (ch >= 65 && ch <= 90) || (ch >= 48 && ch <= 57) || ch === 95;
        if (!ok) {
          isCode = false;
          break;
        }
      }
      if (isCode) {
        const err = new Error(errPayload.slice(sepIdx + 2));
        err.code = prefix;
        return err;
      }
    }
    return new Error(errPayload);
  }
  const err = new Error(errPayload.message || 'RPC error');
  if (errPayload.code) {
    err.code = errPayload.code;
  }
  return err;
}

function encodeRpcFrame(msg, format) {
  const json = JSON.stringify(msg);
  if (format === 'newline-json') {
    return Buffer.from(json + '\n', 'utf8');
  }
  const body = Buffer.from(json, 'utf8');
  const header = Buffer.from('Content-Length: ' + body.length + '\r\n\r\n', 'ascii');
  return Buffer.concat([header, body]);
}

function parseContentLengthHeader(headerStr) {
  const lines = headerStr.split('\n');
  let contentLength = null;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trim();
    if (!line) {
      continue;
    }
    const colonIdx = line.indexOf(':');
    if (colonIdx === -1) {
      continue;
    }
    const key = line.slice(0, colonIdx).trim().toLowerCase();
    if (key === 'content-length') {
      if (contentLength !== null) {
        throw new Error('Duplicate Content-Length header');
      }
      const valStr = line.slice(colonIdx + 1).trim();
      if (!valStr) {
        throw new Error('Invalid empty Content-Length header');
      }
      for (let j = 0; j < valStr.length; j++) {
        const ch = valStr.charCodeAt(j);
        if (ch < 48 || ch > 57) {
          throw new Error('Invalid Content-Length header: ' + valStr);
        }
      }
      const len = Number.parseInt(valStr, 10);
      if (!Number.isSafeInteger(len) || len < 0 || len > MAX_RPC_FRAME_BYTES) {
        throw new Error('Out-of-range Content-Length header: ' + valStr);
      }
      contentLength = len;
    }
  }
  if (contentLength === null) {
    throw new Error('Missing Content-Length header');
  }
  return contentLength;
}

function isBenignPipeCloseError(err) {
  const code = err && err.code;
  return (
    code === 'EPIPE' ||
    code === 'EOF' ||
    code === 'ECONNRESET' ||
    code === 'ERR_STREAM_DESTROYED' ||
    code === 'ERR_STREAM_WRITE_AFTER_END'
  );
}

function sendStdioFrame(msg) {
  const transport = bridgeState.stdioTransport;
  if (!transport || !transport.active) {
    return false;
  }
  const out = transport.output;
  if (!out || out.destroyed || out.writableEnded) {
    rpc.stopStdioTransport();
    return false;
  }
  const buf = encodeRpcFrame(msg, transport.format);
  try {
    transport.rawWrite(buf);
    return true;
  } catch (err) {
    if (isBenignPipeCloseError(err)) {
      rpc.stopStdioTransport();
      return false;
    }
    throw err;
  }
}

function drainStdioBuffer(transport, onMessage) {
  if (transport.format === 'newline-json') {
    while (true) {
      const nlIdx = transport.buffer.indexOf(0x0a);
      if (nlIdx === -1) {
        if (transport.buffer.length > MAX_RPC_FRAME_BYTES) {
          throw new Error('RPC line exceeds maximum size');
        }
        break;
      }
      const lineStr = transport.buffer.subarray(0, nlIdx).toString('utf8').trim();
      transport.buffer = transport.buffer.subarray(nlIdx + 1);
      if (!lineStr) {
        continue;
      }
      if (lineStr.length > MAX_RPC_FRAME_BYTES) {
        throw new Error('RPC line exceeds maximum size');
      }
      onMessage(JSON.parse(lineStr));
    }
    return;
  }

  while (true) {
    let lead = 0;
    while (lead < transport.buffer.length) {
      const b = transport.buffer[lead];
      if (b === 0x0d || b === 0x0a) {
        lead++;
      } else {
        break;
      }
    }
    if (lead > 0) {
      transport.buffer = transport.buffer.subarray(lead);
    }

    const searchEnd = Math.min(transport.buffer.length, MAX_HEADER_BYTES);
    const searchSlice = transport.buffer.subarray(0, searchEnd);
    const crlfIdx = searchSlice.indexOf('\r\n\r\n');
    const lfIdx = searchSlice.indexOf('\n\n');
    let headerEnd = -1;
    let bodyStart = -1;
    if (crlfIdx !== -1 && (lfIdx === -1 || crlfIdx <= lfIdx)) {
      headerEnd = crlfIdx;
      bodyStart = crlfIdx + 4;
    } else if (lfIdx !== -1) {
      headerEnd = lfIdx;
      bodyStart = lfIdx + 2;
    } else {
      if (transport.buffer.length >= MAX_HEADER_BYTES) {
        throw new Error('RPC header exceeds maximum size of ' + MAX_HEADER_BYTES + ' bytes');
      }
      break;
    }

    const headerStr = transport.buffer.subarray(0, headerEnd).toString('utf8');
    const contentLength = parseContentLengthHeader(headerStr);
    if (transport.buffer.length < bodyStart + contentLength) {
      break;
    }

    const bodyStr = transport.buffer
      .subarray(bodyStart, bodyStart + contentLength)
      .toString('utf8');
    transport.buffer = transport.buffer.subarray(bodyStart + contentLength);
    onMessage(JSON.parse(bodyStr));
  }
}

// Shared provider, event, tree, custom-document, and command registries live on bridgeState.

function rememberTreeElementHandle(providerId, rawElement, handle) {
  if (rawElement === undefined || rawElement === null || !handle) {
    return;
  }
  let entry = bridgeState.treeElementReverse.get(providerId);
  if (!entry) {
    entry = { seq: 1, objects: new WeakMap(), primitives: new Map() };
    bridgeState.treeElementReverse.set(providerId, entry);
  }
  const isObject = (typeof rawElement === 'object' && rawElement !== null) || typeof rawElement === 'function';
  if (isObject) {
    entry.objects.set(rawElement, handle);
  } else {
    entry.primitives.set(rawElement, handle);
  }
}

function getOrCreateTreeElementHandle(providerId, rawElement) {
  if (rawElement === undefined || rawElement === null) {
    return null;
  }
  let entry = bridgeState.treeElementReverse.get(providerId);
  if (!entry) {
    entry = { seq: 1, objects: new WeakMap(), primitives: new Map() };
    bridgeState.treeElementReverse.set(providerId, entry);
  }
  const isObject = (typeof rawElement === 'object' && rawElement !== null) || typeof rawElement === 'function';
  if (isObject) {
    let handle = entry.objects.get(rawElement);
    if (!handle) {
      handle = `__rustcode_tree_${providerId}_${entry.seq++}`;
      entry.objects.set(rawElement, handle);
    }
    return handle;
  }
  let handle = entry.primitives.get(rawElement);
  if (!handle) {
    handle = `__rustcode_tree_${providerId}_${entry.seq++}`;
    entry.primitives.set(rawElement, handle);
  }
  return handle;
}

function lookupTreeElementHandle(providerId, rawElement) {
  if (rawElement === undefined || rawElement === null) {
    return null;
  }
  if (typeof rawElement === 'string' && bridgeState.treeElements.has(`${providerId}:${rawElement}`)) {
    return rawElement;
  }
  if (typeof rawElement === 'object' && typeof rawElement.id === 'string' && rawElement.id.length > 0) {
    return rawElement.id;
  }
  const entry = bridgeState.treeElementReverse.get(providerId);
  if (!entry) {
    return typeof rawElement === 'string' ? rawElement : null;
  }
  const isObject = (typeof rawElement === 'object' && rawElement !== null) || typeof rawElement === 'function';
  if (isObject) {
    return entry.objects.get(rawElement) || null;
  }
  return entry.primitives.get(rawElement) || (typeof rawElement === 'string' ? rawElement : null);
}

function normalizeIconPathValue(rawIcon) {
  if (typeof rawIcon === 'string') {
    if (rawIcon.startsWith('file://')) {
      return Uri.parse(rawIcon).fsPath;
    }
    return rawIcon;
  }
  if (rawIcon && typeof rawIcon === 'object') {
    if (typeof rawIcon.id === 'string') {
      return rawIcon.id;
    }
    if (typeof rawIcon.fsPath === 'string' || typeof rawIcon.path === 'string') {
      return rawIcon.fsPath || rawIcon.path;
    }
  }
  return null;
}

function normalizeTreeItem(providerId, rawElement, treeItem) {
  const item = treeItem && typeof treeItem === 'object' ? treeItem : { label: String(treeItem ?? '') };
  let label = '';
  if (typeof item.label === 'string') {
    label = item.label;
  } else if (item.label && typeof item.label === 'object' && typeof item.label.label === 'string') {
    label = item.label.label;
  } else if (item.resourceUri) {
    const rawPath = item.resourceUri.fsPath || item.resourceUri.path || String(item.resourceUri);
    const trimmedPath = rawPath.replace(/[\\/]+$/, '');
    const parts = trimmedPath.split(/[\\/]/);
    label = parts[parts.length - 1] || rawPath;
  }

  let tooltip = null;
  if (typeof item.tooltip === 'string') {
    tooltip = item.tooltip;
  } else if (item.tooltip && typeof item.tooltip === 'object' && typeof item.tooltip.value === 'string') {
    tooltip = item.tooltip.value;
  }

  let iconPath = null;
  if (typeof item.iconPath === 'string') {
    iconPath = normalizeIconPathValue(item.iconPath);
  } else if (item.iconPath && typeof item.iconPath === 'object') {
    if (typeof item.iconPath.id === 'string') {
      iconPath = item.iconPath.id;
    } else if (typeof item.iconPath.fsPath === 'string' || typeof item.iconPath.path === 'string') {
      iconPath = item.iconPath.fsPath || item.iconPath.path;
    } else if (item.iconPath.dark || item.iconPath.light) {
      const picked = item.iconPath.dark || item.iconPath.light;
      iconPath = normalizeIconPathValue(picked);
    }
  }

  let itemId = typeof item.id === 'string' && item.id.length > 0 ? item.id : null;
  if (itemId === null && rawElement !== undefined && rawElement !== null) {
    itemId = getOrCreateTreeElementHandle(providerId, rawElement);
  } else if (itemId !== null && rawElement !== undefined && rawElement !== null) {
    rememberTreeElementHandle(providerId, rawElement, itemId);
  }
  if (itemId !== null && rawElement !== undefined) {
    bridgeState.treeElements.set(`${providerId}:${itemId}`, rawElement);
  }

  let resourceUri = null;
  if (item.resourceUri) {
    resourceUri = typeof item.resourceUri === 'string'
      ? item.resourceUri
      : (typeof item.resourceUri.toString === 'function' ? item.resourceUri.toString() : String(item.resourceUri));
  }

  let collapsibleState = 0;
  if (typeof item.collapsibleState === 'number' && Number.isFinite(item.collapsibleState)) {
    const truncated = Math.trunc(item.collapsibleState);
    if (truncated === 0 || truncated === 1 || truncated === 2) {
      collapsibleState = truncated;
    } else if (truncated > 2) {
      collapsibleState = 2;
    }
  } else if (typeof item.collapsibleState === 'string') {
    const lower = item.collapsibleState.toLowerCase();
    if (lower === 'collapsed') {
      collapsibleState = 1;
    } else if (lower === 'expanded') {
      collapsibleState = 2;
    }
  }

  let command = null;
  if (item.command && typeof item.command === 'object' && typeof item.command.command === 'string') {
    const c = item.command;
    command = {
      title: String(c.title !== undefined && c.title !== null ? c.title : ''),
      command: c.command,
      ...(Array.isArray(c.arguments) ? { arguments: c.arguments } : {}),
    };
  }

  let checkboxState = null;
  if (typeof item.checkboxState === 'number') {
    checkboxState = { state: item.checkboxState };
  } else if (item.checkboxState && typeof item.checkboxState === 'object') {
    checkboxState = {
      state: typeof item.checkboxState.state === 'number' ? item.checkboxState.state : 0,
      ...(item.checkboxState.tooltip ? { tooltip: String(item.checkboxState.tooltip) } : {}),
    };
  }

  return {
    id: itemId,
    label,
    description: typeof item.description === 'string' ? item.description : null,
    tooltip,
    collapsibleState,
    iconPath,
    resourceUri,
    contextValue: typeof item.contextValue === 'string' ? item.contextValue : null,
    command,
    ...(checkboxState ? { checkboxState } : {}),
  };
}

function findRegisteredProvider(type, id) {
  const key = `${type}:${id}`;
  let proxy = bridgeState.objectProxies.get(key);
  if (!proxy) {
    for (const [k, p] of bridgeState.objectProxies.entries()) {
      if (k.startsWith(`${type}:`) && p.metadata && p.metadata.selector === id) {
        proxy = p;
        break;
      }
    }
  }
  return proxy || null;
}

function findAllRegisteredProviders(type) {
  const list = [];
  const prefix = `${type}:`;
  for (const [k, p] of bridgeState.objectProxies.entries()) {
    if (k.startsWith(prefix)) {
      list.push(p);
    }
  }
  return list;
}

function parseCustomEditorUri(uri) {
  if (!uri) {
    return Uri.file('');
  }
  if (typeof uri === 'string') {
    return Uri.parse(uri);
  }
  if (uri instanceof Uri) {
    return uri;
  }
  if (typeof uri === 'object' && typeof uri.scheme === 'string') {
    return new Uri(
      uri.scheme,
      uri.authority || '',
      uri.path || uri.fsPath || '',
      uri.query || '',
      uri.fragment || ''
    );
  }
  return Uri.file(String(uri));
}

function revivePosition(raw) {
  if (raw instanceof Position) return raw;
  if (raw && typeof raw === 'object') {
    return new Position(raw.line || 0, raw.character || 0);
  }
  return new Position(0, 0);
}

function reviveRange(raw) {
  if (raw instanceof Range) return raw;
  if (raw && typeof raw === 'object' && raw.start && raw.end) {
    return new Range(revivePosition(raw.start), revivePosition(raw.end));
  }
  return new Range(0, 0, 0, 0);
}

function reviveCallHierarchyItem(raw) {
  if (!raw || typeof raw !== 'object') return raw;
  if (raw instanceof CallHierarchyItem && raw.uri instanceof Uri) {
    return raw;
  }
  return new CallHierarchyItem(
    raw.kind,
    raw.name,
    raw.detail,
    parseCustomEditorUri(raw.uri),
    reviveRange(raw.range),
    reviveRange(raw.selectionRange || raw.range)
  );
}

function reviveTypeHierarchyItem(raw) {
  if (!raw || typeof raw !== 'object') return raw;
  if (raw instanceof TypeHierarchyItem && raw.uri instanceof Uri) {
    return raw;
  }
  return new TypeHierarchyItem(
    raw.kind,
    raw.name,
    raw.detail,
    parseCustomEditorUri(raw.uri),
    reviveRange(raw.range),
    reviveRange(raw.selectionRange || raw.range)
  );
}

function createRpcCancellationToken(params) {
  const cts = new CancellationTokenSource();
  const cancellationId = params && (
    params.cancellationId !== undefined
      ? params.cancellationId
      : (params.tokenId !== undefined ? params.tokenId : params.requestId)
  );
  const key = cancellationId !== undefined && cancellationId !== null ? String(cancellationId) : null;
  if (params && params.token && params.token.isCancellationRequested) {
    cts.cancel();
  }
  if (key) {
    bridgeState.cancellationSources.set(key, cts);
  }
  return {
    token: cts.token,
    cts,
    cleanup() {
      if (key && bridgeState.cancellationSources.get(key) === cts) {
        bridgeState.cancellationSources.delete(key);
      }
    },
  };
}

function cancelIncomingRpcToken(cancellationId) {
  if (cancellationId === undefined || cancellationId === null) {
    return false;
  }
  const key = String(cancellationId);
  const cts = bridgeState.cancellationSources.get(key);
  if (!cts) {
    return false;
  }
  bridgeState.cancellationSources.delete(key);
  cts.cancel();
  return true;
}

async function resolveTextDocumentProxy(params) {
  const ws = require('./vscode-api/workspace');
  if (params && params.document && typeof params.document === 'object' && params.document.uri) {
    if (params.document instanceof ws._TextDocumentProxy) {
      return params.document;
    }
    const upserted = ws._upsertDocumentProxy(params.document);
    if (upserted) {
      return upserted;
    }
  }
  const rawUri = params && params.uri ? params.uri : (params && params.document && params.document.uri);
  if (rawUri) {
    if (typeof ws._getDocumentProxy === 'function') {
      const existing = ws._getDocumentProxy(rawUri);
      if (existing) {
        return existing;
      }
    }
    if (rpc.isLiveStdioMode()) {
      try {
        const fetched = await ws.openTextDocument(rawUri);
        if (fetched && fetched instanceof ws._TextDocumentProxy) {
          return fetched;
        }
      } catch (_) {}
    }
    return new ws._TextDocumentProxy({
      uri: typeof rawUri === 'string' ? rawUri : parseCustomEditorUri(rawUri),
      languageId: (params && params.languageId) || 'plaintext',
      text: (params && typeof params.text === 'string') ? params.text : '',
      version: (params && typeof params.version === 'number') ? params.version : 1,
      isDirty: Boolean(params && params.isDirty),
      isUntitled: Boolean(params && params.isUntitled),
    });
  }
  return new ws._TextDocumentProxy({
    uri: 'untitled:Untitled-1',
    languageId: (params && params.languageId) || 'plaintext',
    text: (params && typeof params.text === 'string') ? params.text : '',
    version: 1,
    isUntitled: true,
  });
}

function formatConsoleArgs(args) {
  if (nodeUtil && typeof nodeUtil.format === 'function') {
    return nodeUtil.format(...args);
  }
  return args.map((a) => (typeof a === 'string' ? a : JSON.stringify(a))).join(' ');
}

function dispatchIncomingStdioMessage(msg) {
  if (!msg || typeof msg !== 'object') {
    return;
  }
  if (msg.type === 'response') {
    const transport = bridgeState.stdioTransport;
    if (!transport) {
      return;
    }
    const entry = transport.pendingCalls.get(msg.id);
    if (!entry) {
      return;
    }
    transport.pendingCalls.delete(msg.id);
    if (entry.timer) {
      clearTimeout(entry.timer);
    }
    if (msg.error !== undefined && msg.error !== null) {
      entry.reject(createRpcError(msg.error));
    } else {
      entry.resolve(msg.result === undefined ? null : msg.result);
    }
    return;
  }

  if (msg.type === 'request') {
    (async () => {
      try {
        const result = await rpc.handleIncomingRequest(msg.method, msg.params || {});
        sendStdioFrame({
          type: 'response',
          id: msg.id,
          result: result === undefined ? null : result,
          error: null,
        });
      } catch (err) {
        const code = err && typeof err.code === 'string' && err.code ? err.code : 'JS_ERROR';
        const message = err && err.message ? err.message : String(err);
        sendStdioFrame({
          type: 'response',
          id: msg.id,
          result: null,
          error: { code, message },
        });
      }
    })();
    return;
  }

  if (msg.type === 'notification') {
    if (msg.channel === 'rpc.cancelRequest' || msg.channel === 'extHost.cancelRequest') {
      const payload = msg.data || {};
      cancelIncomingRpcToken(
        payload.cancellationId !== undefined ? payload.cancellationId : payload.id
      );
      return;
    }
    if (
      msg.channel === 'commands.executeCommand' &&
      msg.data &&
      typeof msg.data === 'object' &&
      bridgeState.commandHandlers.has(msg.data.command)
    ) {
      Promise.resolve(rpc.handleIncomingRequest('commands.executeCommand', msg.data)).catch((err) => {
        if (typeof console !== 'undefined' && console.error) {
          console.error('[RustCode ExtHost] Notification command error:', err);
        }
      });
    } else {
      rpc.dispatchNotification(msg.channel, msg.data);
    }
  }
}

const VALID_JS_IDENT_RE = new RegExp('^[A-Za-z_$][A-Za-z0-9_$]*$');

function buildVscodeEsmWrapperSource(vscodeApiIndex, vscodeApiUrl, exportNames) {
  const safeNames = (exportNames || []).filter((k) => VALID_JS_IDENT_RE.test(k) && k !== 'default');
  const lines = [
    `import { createRequire } from 'node:module';`,
    `const _req = createRequire(${JSON.stringify(vscodeApiUrl)});`,
    `const _vscode = _req(${JSON.stringify(vscodeApiIndex)});`,
    `export default _vscode;`,
  ];
  for (const name of safeNames) {
    lines.push(`export const ${name} = _vscode[${JSON.stringify(name)}];`);
  }
  return lines.join('\n') + '\n';
}

const rpc = {
  installVscodeModuleHook() {
    if (typeof require !== 'function') {
      return;
    }
    try {
      const Module = require('module');
      const path = require('path');
      const url = require('url');
      const vscodeApiIndex = path.resolve(__dirname, 'vscode-api', 'index.js');
      const vscodeApiUrl = url.pathToFileURL(vscodeApiIndex).href;
      const vscodeEsmVirtualUrl = `${vscodeApiUrl}?rustcode-vscode-esm=1`;

      if (!bridgeState.hookStats) {
        bridgeState.hookStats = {
          vscodeHits: 0,
          esmVscodeHits: 0,
          nativePassthroughHits: 0,
          esmHookMode: null,
          isRealNode: Boolean(typeof process !== 'undefined' && process.versions && process.versions.node),
          nodeVersion: (typeof process !== 'undefined' && process.versions && process.versions.node) || null,
        };
      }

      if (!bridgeState.moduleHookInstalled) {
        const origResolveFilename = Module._resolveFilename;
        Module._resolveFilename = function (request, parent, isMain, options) {
          if (request === 'vscode' || request === 'vscode/index') {
            bridgeState.hookStats.vscodeHits += 1;
            return vscodeApiIndex;
          }
          if (
            typeof request === 'string' &&
            (request.startsWith('node:') ||
              (Array.isArray(Module.builtinModules) && Module.builtinModules.includes(request)))
          ) {
            bridgeState.hookStats.nativePassthroughHits += 1;
          }
          return origResolveFilename.call(this, request, parent, isMain, options);
        };
        bridgeState.moduleHookInstalled = true;
      }

      if (!bridgeState.esmHookInstalled) {
        if (typeof Module.registerHooks === 'function') {
          Module.registerHooks({
            resolve(specifier, context, nextResolve) {
              if (specifier === 'vscode' || specifier === 'vscode/index') {
                bridgeState.hookStats.vscodeHits += 1;
                bridgeState.hookStats.esmVscodeHits = (bridgeState.hookStats.esmVscodeHits || 0) + 1;
                return {
                  url: vscodeEsmVirtualUrl,
                  format: 'module',
                  shortCircuit: true,
                };
              }
              return nextResolve(specifier, context);
            },
            load(moduleUrl, context, nextLoad) {
              if (moduleUrl === vscodeEsmVirtualUrl) {
                const apiObj = require(vscodeApiIndex);
                const source = buildVscodeEsmWrapperSource(
                  vscodeApiIndex,
                  vscodeApiUrl,
                  Object.keys(apiObj || {})
                );
                return {
                  format: 'module',
                  source,
                  shortCircuit: true,
                };
              }
              return nextLoad(moduleUrl, context);
            },
          });
          bridgeState.esmHookInstalled = true;
          bridgeState.hookStats.esmHookMode = 'registerHooks';
        } else if (typeof Module.register === 'function') {
          const loaderCode = [
            `import { createRequire } from 'node:module';`,
            `const TARGET_INDEX = ${JSON.stringify(vscodeApiIndex)};`,
            `const TARGET_URL = ${JSON.stringify(vscodeApiUrl)};`,
            `const VIRTUAL_URL = ${JSON.stringify(vscodeEsmVirtualUrl)};`,
            `const IDENT_RE = new RegExp('^[A-Za-z_$][A-Za-z0-9_$]*$');`,
            `export async function resolve(specifier, context, nextResolve) {`,
            `  if (specifier === 'vscode' || specifier === 'vscode/index') {`,
            `    return { url: VIRTUAL_URL, format: 'module', shortCircuit: true };`,
            `  }`,
            `  return nextResolve(specifier, context);`,
            `}`,
            `export async function load(moduleUrl, context, nextLoad) {`,
            `  if (moduleUrl === VIRTUAL_URL) {`,
            `    const req = createRequire(TARGET_URL);`,
            `    const keys = Object.keys(req(TARGET_INDEX) || {}).filter((k) => IDENT_RE.test(k) && k !== 'default');`,
            `    const lines = [`,
            `      "import { createRequire } from 'node:module';",`,
            `      "const _req = createRequire(" + JSON.stringify(TARGET_URL) + ");",`,
            `      "const _vscode = _req(" + JSON.stringify(TARGET_INDEX) + ");",`,
            `      "export default _vscode;",`,
            `      ...keys.map((k) => "export const " + k + " = _vscode[" + JSON.stringify(k) + "];"),`,
            `    ];`,
            `    return { format: 'module', source: lines.join('\\n'), shortCircuit: true };`,
            `  }`,
            `  return nextLoad(moduleUrl, context);`,
            `}`,
          ].join('\n');
          Module.register('data:text/javascript,' + encodeURIComponent(loaderCode));
          bridgeState.esmHookInstalled = true;
          bridgeState.hookStats.esmHookMode = 'register';
        }
      }
    } catch (_) {}
  },

  getModuleResolutionDiagnostics() {
    const isNode = Boolean(typeof process !== 'undefined' && process.versions && process.versions.node);
    const stats = bridgeState.hookStats || {};
    return {
      hookInstalled: Boolean(bridgeState.moduleHookInstalled),
      esmHookInstalled: Boolean(bridgeState.esmHookInstalled),
      esmHookMode: stats.esmHookMode || null,
      mode: isNode ? 'native-node' : 'shim',
      nodeVersion: isNode ? process.versions.node : null,
      vscodeHits: stats.vscodeHits || 0,
      esmVscodeHits: stats.esmVscodeHits || 0,
      nativePassthroughHits: stats.nativePassthroughHits || 0,
      nativeBuiltinsAvailable: isNode,
    };
  },

  registerInitHook(fn) {
    if (typeof fn === 'function') {
      bridgeState.initHooks.push(fn);
    }
  },

  isLiveStdioMode() {
    return Boolean(bridgeState.stdioTransport && bridgeState.stdioTransport.active);
  },

  hasSyncTransport() {
    return Boolean(ops.op_rpc_call_sync || bridgeState.syncHandler);
  },

  setSyncHandler(fn) {
    bridgeState.syncHandler = typeof fn === 'function' ? fn : null;
  },

  startStdioTransport(options = {}) {
    rpc.installVscodeModuleHook();
    if (bridgeState.stdioTransport && bridgeState.stdioTransport.active) {
      rpc.stopStdioTransport();
    }
    if (typeof Buffer === 'undefined' || typeof process === 'undefined') {
      throw new Error('Stdio RPC transport requires Node.js Buffer and process');
    }
    const input = options.input || process.stdin;
    const output = options.output || process.stdout;
    const formatEnv = (process.env && process.env.RUSTCODE_RPC_FORMAT) || 'content-length';
    const format = options.format || formatEnv;
    const redirectConsole = options.redirectConsole !== false;
    const rawWrite = output.write.bind(output);

    let origConsole = null;
    let origStdoutWrite = null;
    if (redirectConsole && process.stderr) {
      const stderrWrite = process.stderr.write.bind(process.stderr);
      const safeStderrWrite = (chunk, encoding, cb) => {
        if (!process.stderr || process.stderr.destroyed || process.stderr.writableEnded) {
          if (typeof encoding === 'function') {
            encoding();
          } else if (typeof cb === 'function') {
            cb();
          }
          return false;
        }
        try {
          return stderrWrite(chunk, encoding, cb);
        } catch (err) {
          if (isBenignPipeCloseError(err)) {
            return false;
          }
          throw err;
        }
      };
      origConsole = {
        log: console.log,
        info: console.info,
        debug: console.debug,
        warn: console.warn,
      };
      const logToStderr = (...args) => {
        safeStderrWrite(formatConsoleArgs(args) + '\n');
      };
      console.log = logToStderr;
      console.info = logToStderr;
      console.debug = logToStderr;
      console.warn = logToStderr;

      if (output === process.stdout) {
        origStdoutWrite = process.stdout.write;
        process.stdout.write = (chunk, encoding, cb) => safeStderrWrite(chunk, encoding, cb);
      }

      if (!bridgeState.stderrErrorGuardInstalled && typeof process.stderr.on === 'function') {
        bridgeState.stderrErrorGuardInstalled = true;
        process.stderr.on('error', (err) => {
          if (isBenignPipeCloseError(err)) {
            return;
          }
        });
      }
    }

    if (
      output === process.stdout &&
      !bridgeState.stdoutErrorGuardInstalled &&
      typeof process.stdout.on === 'function'
    ) {
      bridgeState.stdoutErrorGuardInstalled = true;
      process.stdout.on('error', (err) => {
        if (isBenignPipeCloseError(err)) {
          if (bridgeState.stdioTransport && bridgeState.stdioTransport.active) {
            rpc.stopStdioTransport();
          }
          return;
        }
      });
    }

    const transport = {
      input,
      output,
      format,
      active: true,
      buffer: Buffer.alloc(0),
      pendingCalls: new Map(),
      nextRpcId: 1,
      rawWrite,
      origConsole,
      origStdoutWrite,
      onData: null,
      onEnd: null,
      onError: null,
      onOutputError: null,
      onUnhandledRejection: null,
      stop: () => rpc.stopStdioTransport(),
    };

    transport.onData = (chunk) => {
      if (!transport.active) {
        return;
      }
      const bufChunk = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, 'utf8');
      transport.buffer = transport.buffer.length === 0
        ? bufChunk
        : Buffer.concat([transport.buffer, bufChunk]);
      try {
        drainStdioBuffer(transport, dispatchIncomingStdioMessage);
      } catch (err) {
        transport.buffer = Buffer.alloc(0);
        if (process.stderr && !process.stderr.destroyed && !process.stderr.writableEnded) {
          try {
            process.stderr.write('[RustCode ExtHost] Stdio frame error: ' + err.message + '\n');
          } catch (_) {}
        }
        rpc.stopStdioTransport();
      }
    };

    transport.onEnd = () => {
      rpc.stopStdioTransport();
    };

    transport.onError = () => {
      rpc.stopStdioTransport();
    };

    transport.onOutputError = (err) => {
      if (isBenignPipeCloseError(err)) {
        if (transport.active) {
          rpc.stopStdioTransport();
        }
        return;
      }
      if (transport.active) {
        rpc.stopStdioTransport();
      }
    };

    if (typeof process !== 'undefined' && typeof process.on === 'function' && options.catchUnhandledRejections !== false) {
      transport.onUnhandledRejection = (reason) => {
        if (process.stderr && !process.stderr.destroyed && !process.stderr.writableEnded) {
          const detail = reason && reason.stack ? reason.stack : String(reason);
          try {
            process.stderr.write('[RustCode ExtHost] Unhandled promise rejection: ' + detail + '\n');
          } catch (_) {}
        }
      };
      process.on('unhandledRejection', transport.onUnhandledRejection);
    }

    bridgeState.stdioTransport = transport;
    input.on('data', transport.onData);
    input.on('end', transport.onEnd);
    input.on('error', transport.onError);
    if (output && typeof output.on === 'function') {
      output.on('error', transport.onOutputError);
    }
    if (typeof input.resume === 'function') {
      input.resume();
    }
    Promise.resolve().then(() => {
      if (!transport.active) {
        return;
      }
      for (const hook of bridgeState.initHooks) {
        try {
          Promise.resolve(hook()).catch(() => {});
        } catch (_) {}
      }
    });
    return transport;
  },

  stopStdioTransport() {
    const transport = bridgeState.stdioTransport;
    if (!transport) {
      return;
    }
    transport.active = false;
    transport.buffer = Buffer.alloc(0);
    bridgeState.stdioTransport = null;

    if (transport.input) {
      if (typeof transport.input.off === 'function') {
        transport.input.off('data', transport.onData);
        transport.input.off('end', transport.onEnd);
        transport.input.off('error', transport.onError);
      } else if (typeof transport.input.removeListener === 'function') {
        transport.input.removeListener('data', transport.onData);
        transport.input.removeListener('end', transport.onEnd);
        transport.input.removeListener('error', transport.onError);
      }
      if (typeof transport.input.pause === 'function') {
        transport.input.pause();
      }
    }

    if (transport.output && transport.onOutputError) {
      if (typeof transport.output.off === 'function') {
        transport.output.off('error', transport.onOutputError);
      } else if (typeof transport.output.removeListener === 'function') {
        transport.output.removeListener('error', transport.onOutputError);
      }
      transport.onOutputError = null;
    }

    if (transport.onUnhandledRejection && typeof process !== 'undefined') {
      if (typeof process.off === 'function') {
        process.off('unhandledRejection', transport.onUnhandledRejection);
      } else if (typeof process.removeListener === 'function') {
        process.removeListener('unhandledRejection', transport.onUnhandledRejection);
      }
      transport.onUnhandledRejection = null;
    }

    if (transport.origConsole) {
      console.log = transport.origConsole.log;
      console.info = transport.origConsole.info;
      console.debug = transport.origConsole.debug;
      console.warn = transport.origConsole.warn;
    }
    if (transport.origStdoutWrite && typeof process !== 'undefined' && process.stdout) {
      process.stdout.write = transport.origStdoutWrite;
    }

    for (const entry of transport.pendingCalls.values()) {
      if (entry.timer) {
        clearTimeout(entry.timer);
      }
      const closeErr = new Error('RPC stdio transport closed');
      closeErr.code = 'ERR_RPC_CLOSED';
      entry.reject(closeErr);
    }
    transport.pendingCalls.clear();
  },

  // Asynchronous RPC call to Rust Core
  async call(method, params = {}, options = {}) {
    if (ops.op_rpc_call) {
      const raw = await ops.op_rpc_call(method, JSON.stringify(params));
      const parsed = typeof raw === 'string' ? JSON.parse(raw) : raw;
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed) && parsed.error) {
        throw createRpcError(parsed.error);
      }
      return parsed;
    }
    if (bridgeState.stdioTransport && bridgeState.stdioTransport.active) {
      const transport = bridgeState.stdioTransport;
      const id = transport.nextRpcId++;
      return new Promise((resolve, reject) => {
        const entry = { resolve, reject, timer: null };
        if (options && typeof options.timeoutMs === 'number' && options.timeoutMs > 0) {
          entry.timer = setTimeout(() => {
            transport.pendingCalls.delete(id);
            const timeoutErr = new Error(`RPC call '${method}' timed out after ${options.timeoutMs}ms`);
            timeoutErr.code = 'ERR_RPC_TIMEOUT';
            reject(timeoutErr);
          }, options.timeoutMs);
        }
        transport.pendingCalls.set(id, entry);
        if (!sendStdioFrame({
          type: 'request',
          id,
          method,
          params: params === undefined ? {} : params,
        })) {
          if (transport.pendingCalls.delete(id)) {
            if (entry.timer) {
              clearTimeout(entry.timer);
            }
            const closeErr = new Error('RPC stdio transport closed');
            closeErr.code = 'ERR_RPC_CLOSED';
            reject(closeErr);
          }
        }
      });
    }
    // Headless / fallback mock mode
    return null;
  },

  notify(channel, data = {}) {
    if (bridgeState.stdioTransport && bridgeState.stdioTransport.active) {
      return sendStdioFrame({
        type: 'notification',
        channel,
        data: data === undefined ? {} : data,
      });
    }
    return false;
  },

  fireAndForget(method, params = {}) {
    if (bridgeState.stdioTransport && bridgeState.stdioTransport.active && !ops.op_rpc_call) {
      return rpc.notify(method, params);
    }
    try {
      const res = rpc.call(method, params);
      if (res && typeof res.catch === 'function') {
        res.catch(() => {});
      }
      return true;
    } catch (_) {
      return false;
    }
  },

  // Synchronous RPC call for property getters that must return immediately
  callSync(method, params = {}) {
    if (ops.op_rpc_call_sync) {
      const raw = ops.op_rpc_call_sync(method, JSON.stringify(params));
      const parsed = typeof raw === 'string' ? JSON.parse(raw) : raw;
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed) && parsed.error) {
        throw createRpcError(parsed.error);
      }
      return parsed;
    }
    if (bridgeState.syncHandler) {
      return bridgeState.syncHandler(method, params);
    }
    return null;
  },

  // Subscribable event helper
  createEvent(channel) {
    return function onEvent(listener, thisArgs, disposables) {
      const id = `${channel}_${bridgeState.nextId++}`;
      const callback = thisArgs ? listener.bind(thisArgs) : listener;

      let subs = bridgeState.eventSubscribers.get(channel);
      if (!subs) {
        subs = new Map();
        bridgeState.eventSubscribers.set(channel, subs);
      }
      subs.set(id, callback);

      const disposable = {
        dispose() {
          const s = bridgeState.eventSubscribers.get(channel);
          if (s) {
            s.delete(id);
          }
        },
      };

      if (disposables && Array.isArray(disposables)) {
        disposables.push(disposable);
      }
      return disposable;
    };
  },

  // Dispatch an incoming notification from Rust Core to JS event subscribers
  dispatchNotification(channel, data) {
    if (channel === 'rpc.cancelRequest' || channel === 'extHost.cancelRequest') {
      const payload = data || {};
      cancelIncomingRpcToken(
        payload.cancellationId !== undefined ? payload.cancellationId : payload.id
      );
      return;
    }
    const subs = bridgeState.eventSubscribers.get(channel);
    if (subs) {
      for (const cb of subs.values()) {
        try {
          cb(data);
        } catch (err) {
          console.error(`[RustCode ExtHost] Error in event listener for '${channel}':`, err);
        }
      }
    }
  },

  cancelIncomingRequest(cancellationId) {
    return cancelIncomingRpcToken(cancellationId);
  },

  createCancellationToken(params) {
    return createRpcCancellationToken(params);
  },

  // Register an extension provider proxy object so Rust Core can invoke provider methods
  registerObjectProxy(type, id, provider, methods, metadata = {}) {
    const key = `${type}:${id}`;
    bridgeState.objectProxies.set(key, { provider, methods, metadata });

    if (ops.op_register_provider) {
      ops.op_register_provider(type, id, JSON.stringify(methods), JSON.stringify(metadata));
    }

    rpc.fireAndForget('extHost.registerProvider', {
      type,
      id,
      methods,
      selector: metadata.selector || '*',
      ...(metadata.documentSelector ? { documentSelector: metadata.documentSelector } : {}),
      triggerCharacters: metadata.triggerCharacters || [],
      ...(metadata.metadata ? { metadata: metadata.metadata } : {}),
    });

    return {
      dispose() {
        bridgeState.objectProxies.delete(key);
        if (type === 'TreeDataProvider' || type === 'TreeData') {
          const prefix = `${id}:`;
          for (const elemKey of Array.from(bridgeState.treeElements.keys())) {
            if (elemKey.startsWith(prefix)) {
              bridgeState.treeElements.delete(elemKey);
            }
          }
          bridgeState.treeElementReverse.delete(id);
        }
        if (ops.op_unregister_provider) {
          ops.op_unregister_provider(type, id);
        }
        rpc.fireAndForget('extHost.unregisterProvider', { type, id });
      },
    };
  },

  registerCommandHandler(command, handler) {
    const token = bridgeState.nextCommandToken++;
    bridgeState.commandHandlers.set(command, { token, handler });
    return token;
  },

  unregisterCommandHandler(command, tokenOrHandler) {
    const entry = bridgeState.commandHandlers.get(command);
    if (!entry) {
      return false;
    }
    if (typeof tokenOrHandler === 'number') {
      if (entry && typeof entry === 'object' && entry.token === tokenOrHandler) {
        bridgeState.commandHandlers.delete(command);
        return true;
      }
      return false;
    }
    const existingHandler = typeof entry === 'function' ? entry : entry.handler;
    if (!tokenOrHandler || existingHandler === tokenOrHandler) {
      bridgeState.commandHandlers.delete(command);
      return true;
    }
    return false;
  },

  hasCommandHandler(command) {
    return bridgeState.commandHandlers.has(command);
  },

  getCommandHandler(command) {
    const entry = bridgeState.commandHandlers.get(command);
    if (!entry) {
      return undefined;
    }
    return typeof entry === 'function' ? entry : entry.handler;
  },

  listCommandHandlers() {
    return Array.from(bridgeState.commandHandlers.keys());
  },

  registerInputValidator(clientId, fn) {
    if (clientId && typeof fn === 'function') {
      bridgeState.inputValidators.set(clientId, fn);
    }
  },

  unregisterInputValidator(clientId) {
    if (clientId) {
      bridgeState.inputValidators.delete(clientId);
    }
  },

  resolveTreeElementHandle(providerId, rawElement) {
    return lookupTreeElementHandle(providerId, rawElement);
  },

  lookupTreeElementByHandle(providerId, handle) {
    if (!providerId || !handle) return undefined;
    return bridgeState.treeElements.get(`${providerId}:${handle}`);
  },

  createWebviewPanelProxy(id, viewType, title, options = {}) {
    let _html = '';
    let _disposed = false;
    let _title = title;
    let _iconPath = undefined;
    let _active = true;
    let _visible = true;
    let _viewColumn = options && typeof options.viewColumn === 'number' ? options.viewColumn : 1;
    const messageEvent = rpc.createEvent(`webview.onDidReceiveMessage.${id}`);
    const disposeEvent = rpc.createEvent(`webview.onDidDispose.${id}`);
    const viewStateEvent = rpc.createEvent(`webview.onDidChangeViewState.${id}`);

    const webview = {
      get html() {
        return _html;
      },
      set html(value) {
        if (_disposed) {
          return;
        }
        _html = String(value ?? '');
        rpc.fireAndForget('window.setWebviewHtml', { id, html: _html });
      },
      postMessage(message) {
        if (_disposed) {
          return Promise.resolve(false);
        }
        return rpc.call('window.postMessageToWebview', { id, message }).catch((err) => {
          if (err && err.code === 'ERR_RPC_CLOSED') {
            return false;
          }
          throw err;
        });
      },
      onDidReceiveMessage: messageEvent,
      options: options || {},
      cspSource: 'rustcode-webview:',
      asWebviewUri(uri) {
        if (!uri) return uri;
        const parsed = typeof uri === 'string' ? Uri.file(uri) : uri;
        if (parsed && parsed.scheme === 'file' && typeof parsed.path === 'string') {
          return Uri.from({
            scheme: 'rustcode-webview',
            authority: 'local',
            path: parsed.path,
          });
        }
        return uri;
      },
    };

    return {
      id,
      viewType,
      get title() { return _title; },
      set title(v) {
        _title = String(v ?? '');
        if (!_disposed) {
          rpc.fireAndForget('window.setWebviewTitle', { id, title: _title });
        }
      },
      get iconPath() { return _iconPath; },
      set iconPath(v) { _iconPath = v; },
      get active() { return _active; },
      get visible() { return _visible; },
      get viewColumn() { return _viewColumn; },
      webview,
      reveal(viewColumn, preserveFocus) {
        if (_disposed) {
          return;
        }
        if (typeof viewColumn === 'number') {
          _viewColumn = viewColumn;
        }
        rpc.fireAndForget('window.revealWebviewPanel', {
          id,
          viewColumn,
          preserveFocus: Boolean(preserveFocus),
        });
      },
      dispose() {
        if (_disposed) {
          return;
        }
        _disposed = true;
        _active = false;
        _visible = false;
        rpc.fireAndForget('window.disposeWebviewPanel', { id });
        rpc.dispatchNotification(`webview.onDidDispose.${id}`, {});
        bridgeState.eventSubscribers.delete(`webview.onDidReceiveMessage.${id}`);
        bridgeState.eventSubscribers.delete(`webview.onDidDispose.${id}`);
        bridgeState.eventSubscribers.delete(`webview.onDidChangeViewState.${id}`);
      },
      onDidDispose: disposeEvent,
      onDidChangeViewState: viewStateEvent,
    };
  },

  // Handle incoming request dispatched from Rust Core
  async handleIncomingRequest(method, params = {}) {
    if (method === 'rpc.cancelRequest' || method === 'extHost.cancelRequest') {
      const cancelled = cancelIncomingRpcToken(
        params.cancellationId !== undefined ? params.cancellationId : params.id
      );
      return { cancelled };
    }
    if (method === 'extHost.ping') {
      const m = typeof process !== 'undefined' && typeof process.memoryUsage === 'function'
        ? process.memoryUsage()
        : null;
      return {
        pong: true,
        pid: typeof process !== 'undefined' ? process.pid : 0,
        echo: params || {},
        uptimeMs: typeof process !== 'undefined' && typeof process.uptime === 'function'
          ? Math.round(process.uptime() * 1000)
          : 0,
        memory: m
          ? {
            rssBytes: m.rss,
            heapTotalBytes: m.heapTotal,
            heapUsedBytes: m.heapUsed,
            externalBytes: m.external || 0,
          }
          : null,
      };
    }

    // --- Language Providers (ALL receive real TextDocumentProxy + real CancellationToken) ---

    const withDocAndToken = async (fn) => {
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        const doc = await resolveTextDocumentProxy(params);
        return await fn(doc, token);
      } finally {
        cleanup();
      }
    };

    if (method === 'languages.provideDocumentFormattingEdits' || method === 'DocumentFormatting.provideDocumentFormattingEdits') {
      const { providerId, options } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentFormatting', providerId, 'provideDocumentFormattingEdits', doc, options || { tabSize: 4, insertSpaces: true }, token)
      );
    }
    if (method === 'languages.provideDocumentRangeFormattingEdits' || method === 'DocumentRangeFormatting.provideDocumentRangeFormattingEdits') {
      const { providerId, range, options } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentRangeFormatting', providerId, 'provideDocumentRangeFormattingEdits', doc, reviveRange(range), options || { tabSize: 4, insertSpaces: true }, token)
      );
    }
    if (method === 'languages.provideOnTypeFormattingEdits' || method === 'OnTypeFormatting.provideOnTypeFormattingEdits') {
      const { providerId, position, ch, options } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('OnTypeFormatting', providerId, 'provideOnTypeFormattingEdits', doc, revivePosition(position), String(ch ?? ''), options || { tabSize: 4, insertSpaces: true }, token)
      );
    }
    if (method === 'languages.provideCodeActions' || method === 'CodeAction.provideCodeActions') {
      const { providerId, range, context } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('CodeAction', providerId, 'provideCodeActions', doc, reviveRange(range), context || { diagnostics: [], triggerKind: 1 }, token)
      );
    }
    if (method === 'languages.resolveCodeAction' || method === 'CodeAction.resolveCodeAction') {
      const { providerId, codeAction } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CodeAction', providerId, 'resolveCodeAction', codeAction, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideCompletionItems') {
      const { providerId, position, triggerCharacter, context } = params;
      const completionContext = context || {
        triggerKind: triggerCharacter ? 1 : 0,
        triggerCharacter: triggerCharacter || undefined,
      };
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Completion', providerId, 'provideCompletionItems', doc, revivePosition(position), token, completionContext)
      );
    }
    if (method === 'languages.resolveCompletionItem') {
      const { providerId, item } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('Completion', providerId, 'resolveCompletionItem', item, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideHover') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Hover', providerId, 'provideHover', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideDefinition') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Definition', providerId, 'provideDefinition', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideDeclaration') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Declaration', providerId, 'provideDeclaration', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideSignatureHelp') {
      const { providerId, position, context } = params;
      const sigContext = context || { triggerKind: 1, isRetrigger: false };
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('SignatureHelp', providerId, 'provideSignatureHelp', doc, revivePosition(position), token, sigContext)
      );
    }
    if (method === 'languages.provideReferences') {
      const { providerId, position, context } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('References', providerId, 'provideReferences', doc, revivePosition(position), context || { includeDeclaration: true }, token)
      );
    }
    if (method === 'languages.provideImplementation') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Implementation', providerId, 'provideImplementation', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideTypeDefinition') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('TypeDefinition', providerId, 'provideTypeDefinition', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.prepareRename') {
      const { providerId, position } = params;
      const proxy = findRegisteredProvider('Rename', providerId);
      if (!proxy || !proxy.provider || typeof proxy.provider.prepareRename !== 'function') {
        return null;
      }
      return await withDocAndToken((doc, token) =>
        proxy.provider.prepareRename(doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideRenameEdits') {
      const { providerId, position, newName } = params;
      return await withDocAndToken(async (doc, token) => {
        const res = await this.invokeProvider('Rename', providerId, 'provideRenameEdits', doc, revivePosition(position), newName, token);
        return res && typeof res.toJSON === 'function' ? res.toJSON() : res;
      });
    }
    if (method === 'languages.provideDocumentSemanticTokens') {
      const { providerId } = params;
      const proxy = findRegisteredProvider('SemanticTokens', providerId);
      return await withDocAndToken(async (doc, token) => {
        const res = await this.invokeProvider('SemanticTokens', providerId, 'provideDocumentSemanticTokens', doc, token);
        const legend = (proxy && proxy.metadata && proxy.metadata.legend) || { tokenTypes: [], tokenModifiers: [] };
        const data = res && res.data ? Array.from(res.data) : [];
        return { resultId: res && res.resultId ? res.resultId : null, data, legend };
      });
    }
    if (method === 'languages.provideDocumentSemanticTokensEdits') {
      const { providerId, previousResultId } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('SemanticTokens', providerId, 'provideDocumentSemanticTokensEdits', doc, previousResultId, token)
      );
    }
    if (method === 'languages.provideDocumentRangeSemanticTokens') {
      const { providerId, range } = params;
      const proxy = findRegisteredProvider('DocumentRangeSemanticTokens', providerId);
      return await withDocAndToken(async (doc, token) => {
        const res = await this.invokeProvider('DocumentRangeSemanticTokens', providerId, 'provideDocumentRangeSemanticTokens', doc, reviveRange(range), token);
        const legend = (proxy && proxy.metadata && proxy.metadata.legend) || { tokenTypes: [], tokenModifiers: [] };
        const data = res && res.data ? Array.from(res.data) : [];
        return { resultId: res && res.resultId ? res.resultId : null, data, legend };
      });
    }
    if (method === 'languages.provideInlayHints') {
      const { providerId, range } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('InlayHints', providerId, 'provideInlayHints', doc, reviveRange(range), token)
      );
    }
    if (method === 'languages.resolveInlayHint') {
      const { providerId, hint } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('InlayHints', providerId, 'resolveInlayHint', hint, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideCodeLenses') {
      const { providerId } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('CodeLens', providerId, 'provideCodeLenses', doc, token)
      );
    }
    if (method === 'languages.resolveCodeLens') {
      const { providerId, codeLens } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CodeLens', providerId, 'resolveCodeLens', codeLens, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideDocumentLinks') {
      const { providerId } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentLink', providerId, 'provideDocumentLinks', doc, token)
      );
    }
    if (method === 'languages.resolveDocumentLink') {
      const { providerId, link } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('DocumentLink', providerId, 'resolveDocumentLink', link, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.prepareCallHierarchy') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('CallHierarchy', providerId, 'prepareCallHierarchy', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideCallHierarchyIncomingCalls') {
      const { providerId, item } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CallHierarchy', providerId, 'provideCallHierarchyIncomingCalls', reviveCallHierarchyItem(item), token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideCallHierarchyOutgoingCalls') {
      const { providerId, item } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CallHierarchy', providerId, 'provideCallHierarchyOutgoingCalls', reviveCallHierarchyItem(item), token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.prepareTypeHierarchy') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('TypeHierarchy', providerId, 'prepareTypeHierarchy', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideTypeHierarchySupertypes') {
      const { providerId, item } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TypeHierarchy', providerId, 'provideTypeHierarchySupertypes', reviveTypeHierarchyItem(item), token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideTypeHierarchySubtypes') {
      const { providerId, item } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TypeHierarchy', providerId, 'provideTypeHierarchySubtypes', reviveTypeHierarchyItem(item), token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideDocumentSymbols') {
      const { providerId } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentSymbol', providerId, 'provideDocumentSymbols', doc, token)
      );
    }
    if (method === 'languages.provideWorkspaceSymbols') {
      const { providerId, query } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('WorkspaceSymbol', providerId, 'provideWorkspaceSymbols', String(query ?? ''), token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.resolveWorkspaceSymbol') {
      const { providerId, symbol } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('WorkspaceSymbol', providerId, 'resolveWorkspaceSymbol', symbol, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'languages.provideDocumentHighlights') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentHighlight', providerId, 'provideDocumentHighlights', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideFoldingRanges') {
      const { providerId, context } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('FoldingRange', providerId, 'provideFoldingRanges', doc, context || {}, token)
      );
    }
    if (method === 'languages.provideSelectionRanges') {
      const { providerId, positions } = params;
      const posList = Array.isArray(positions) ? positions.map(revivePosition) : [];
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('SelectionRange', providerId, 'provideSelectionRanges', doc, posList, token)
      );
    }
    if (method === 'languages.provideLinkedEditingRanges') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('LinkedEditingRange', providerId, 'provideLinkedEditingRanges', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideDocumentColors') {
      const { providerId } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Color', providerId, 'provideDocumentColors', doc, token)
      );
    }
    if (method === 'languages.provideColorPresentations') {
      const { providerId, color, range } = params;
      const colorObj = color instanceof Color
        ? color
        : new Color((color && color.red) || 0, (color && color.green) || 0, (color && color.blue) || 0, (color && color.alpha) ?? 1);
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('Color', providerId, 'provideColorPresentations', colorObj, { document: doc, range: reviveRange(range) }, token)
      );
    }
    if (method === 'languages.provideEvaluatableExpression') {
      const { providerId, position } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('EvaluatableExpression', providerId, 'provideEvaluatableExpression', doc, revivePosition(position), token)
      );
    }
    if (method === 'languages.provideInlineValues') {
      const { providerId, viewPort, context } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('InlineValues', providerId, 'provideInlineValues', doc, reviveRange(viewPort), context || {}, token)
      );
    }
    if (method === 'languages.provideDocumentDropEdits') {
      const { providerId, position, dataTransfer } = params;
      const dt = dataTransfer instanceof DataTransfer ? dataTransfer : new DataTransfer(dataTransfer || {});
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentDropEdit', providerId, 'provideDocumentDropEdits', doc, revivePosition(position), dt, token)
      );
    }
    if (method === 'languages.prepareDocumentPaste') {
      const { providerId, ranges, dataTransfer } = params;
      const rangeList = Array.isArray(ranges) ? ranges.map(reviveRange) : [];
      const dt = dataTransfer instanceof DataTransfer ? dataTransfer : new DataTransfer(dataTransfer || {});
      return await withDocAndToken(async (doc, token) => {
        await this.invokeProvider('DocumentPasteEdit', providerId, 'prepareDocumentPaste', doc, rangeList, dt, token);
        return dt.toJSON();
      });
    }
    if (method === 'languages.provideDocumentPasteEdits') {
      const { providerId, ranges, dataTransfer, context } = params;
      const rangeList = Array.isArray(ranges) ? ranges.map(reviveRange) : [];
      const dt = dataTransfer instanceof DataTransfer ? dataTransfer : new DataTransfer(dataTransfer || {});
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('DocumentPasteEdit', providerId, 'provideDocumentPasteEdits', doc, rangeList, dt, context || {}, token)
      );
    }

    // --- Notebooks ---

    if (method === 'notebooks.deserializeNotebook' || method === 'NotebookSerializer.deserializeNotebook') {
      const { providerId, notebookType, content } = params;
      const id = providerId || notebookType;
      let bytes;
      if (content instanceof Uint8Array) {
        bytes = content;
      } else if (Array.isArray(content)) {
        bytes = Uint8Array.from(content);
      } else if (typeof content === 'string') {
        bytes = typeof TextEncoder !== 'undefined'
          ? new TextEncoder().encode(content)
          : Uint8Array.from(Array.from(content).map((c) => c.charCodeAt(0) & 0xff));
      } else {
        bytes = new Uint8Array(0);
      }
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('NotebookSerializer', id, 'deserializeNotebook', bytes, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'notebooks.serializeNotebook' || method === 'NotebookSerializer.serializeNotebook') {
      const { providerId, notebookType, data } = params;
      const id = providerId || notebookType;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        const res = await this.invokeProvider('NotebookSerializer', id, 'serializeNotebook', data, token);
        return res instanceof Uint8Array ? Array.from(res) : res;
      } finally {
        cleanup();
      }
    }
    if (method === 'notebooks.executeCells' || method === 'NotebookController.execute') {
      const { controllerId, providerId, cells, cellIndices, notebook } = params;
      const notebookUri = (notebook && notebook.uri) || '';
      const documents = (cells || []).map((cell, i) => ({
        ...cell,
        index:
          Array.isArray(cellIndices) && typeof cellIndices[i] === 'number'
            ? cellIndices[i]
            : cell.index,
        notebookUri,
        document: cell.document || {
          getText: () => cell.value || '',
          languageId: cell.languageId || '',
        },
      }));
      return await this.invokeProvider(
        'NotebookController',
        controllerId || providerId,
        'execute',
        documents,
        notebook || {}
      );
    }
    if (method === 'notebooks.interruptExecution' || method === 'NotebookController.interrupt') {
      const { controllerId, providerId, notebook } = params;
      return await this.invokeProvider(
        'NotebookController',
        controllerId || providerId,
        'interrupt',
        notebook || {}
      );
    }
    if (method === 'notebooks.provideCellStatusBarItems') {
      const { providerId, cell } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('NotebookCellStatusBarItemProvider', providerId, 'provideCellStatusBarItems', cell, token);
      } finally {
        cleanup();
      }
    }

    // --- SCM ---

    if (method === 'scm.provideOriginalResource' || method === 'SourceControl.provideOriginalResource') {
      const { providerId, sourceControlId, uri } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider(
          'SourceControl',
          providerId || sourceControlId,
          'provideOriginalResource',
          parseCustomEditorUri(uri),
          token
        );
      } finally {
        cleanup();
      }
    }
    if (method === 'scm.acceptInput' || method === 'SourceControl.acceptInput') {
      const { providerId, sourceControlId, value } = params;
      return await this.invokeProvider(
        'SourceControl',
        providerId || sourceControlId,
        'acceptInput',
        value
      );
    }
    if (method === 'scm.provideHistoryItems') {
      const { providerId, sourceControlId, options } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('SourceControl', providerId || sourceControlId, 'provideHistoryItems', options || {}, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'scm.provideHistoryItemChanges') {
      const { providerId, sourceControlId, historyItemId, historyItemParentId } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('SourceControl', providerId || sourceControlId, 'provideHistoryItemChanges', historyItemId, historyItemParentId, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'scm.provideHistoryItemRefs') {
      const { providerId, sourceControlId, initial } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('SourceControl', providerId || sourceControlId, 'provideHistoryItemRefs', initial, token);
      } finally {
        cleanup();
      }
    }

    // --- Debug ---

    if (method === 'debug.provideDebugConfigurations' || method === 'DebugConfiguration.provideDebugConfigurations') {
      const { providerId, debugType, folder } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('DebugConfiguration', providerId || debugType, 'provideDebugConfigurations', folder, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'debug.resolveDebugConfiguration' || method === 'DebugConfiguration.resolveDebugConfiguration') {
      const { providerId, debugType, folder, debugConfiguration, configuration } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('DebugConfiguration', providerId || debugType, 'resolveDebugConfiguration', folder, debugConfiguration || configuration, token);
      } finally {
        cleanup();
      }
    }
    if (
      method === 'debug.resolveDebugConfigurationWithSubstitutedVariables' ||
      method === 'DebugConfiguration.resolveDebugConfigurationWithSubstitutedVariables'
    ) {
      const { providerId, debugType, folder, debugConfiguration, configuration } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('DebugConfiguration', providerId || debugType, 'resolveDebugConfigurationWithSubstitutedVariables', folder, debugConfiguration || configuration, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'debug.createDebugAdapterDescriptor' || method === 'DebugAdapterFactory.createDebugAdapterDescriptor') {
      const { providerId, debugType, session, executable } = params;
      const debugMod = require('./vscode-api/debug');
      const wrappedSession = typeof debugMod._wrapDebugSession === 'function'
        ? debugMod._wrapDebugSession(session)
        : session;
      return await this.invokeProvider('DebugAdapterFactory', providerId || debugType, 'createDebugAdapterDescriptor', wrappedSession, executable);
    }
    if (
      method === 'debug.createDebugAdapterTracker' ||
      method === 'debug.trackerEvent' ||
      method === 'debug.sendInlineAdapterMessage' ||
      method === 'debug.disposeInlineAdapter'
    ) {
      const debugMod = require('./vscode-api/debug');
      return await debugMod._handleDebugRequest(method, params || {});
    }

    // --- Tasks ---

    if (method === 'tasks.provideTasks' || method === 'Task.provideTasks') {
      const { providerId, taskType } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('Task', providerId || taskType, 'provideTasks', token);
      } finally {
        cleanup();
      }
    }
    if (method === 'tasks.resolveTask' || method === 'Task.resolveTask') {
      const { providerId, taskType, task } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('Task', providerId || taskType, 'resolveTask', task, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'tasks.customExecutionInput' || method === 'tasks.customExecutionSetDimensions') {
      const tasksMod = require('./vscode-api/tasks');
      return await tasksMod._handleCustomExecutionEvent(method, params || {});
    }

    // --- Tests ---

    if (method === 'tests.resolveChildren' || method === 'TestController.resolveChildren') {
      const { controllerId, providerId, itemId } = params;
      return await this.invokeProvider('TestController', controllerId || providerId, 'resolveChildren', itemId);
    }
    if (method === 'tests.refreshTests' || method === 'TestController.refreshTests') {
      const { controllerId, providerId } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TestController', controllerId || providerId, 'refreshTests', token);
      } finally {
        cleanup();
      }
    }
    if (method === 'tests.runTests' || method === 'TestController.runTests') {
      const { controllerId, providerId, request } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TestController', controllerId || providerId, 'runTests', request || {}, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'tests.cancelTestRun' || method === 'TestController.cancelTestRun') {
      const { controllerId, providerId, runId } = params || {};
      return await this.invokeProvider('TestController', controllerId || providerId, 'cancelTestRun', runId);
    }
    if (method === 'tests.loadDetailedCoverage' || method === 'TestController.loadDetailedCoverage') {
      const { controllerId, providerId, testRun, fileCoverage } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TestController', controllerId || providerId, 'loadDetailedCoverage', testRun, fileCoverage, token);
      } finally {
        cleanup();
      }
    }

    // --- Authentication ---

    if (method === 'authentication.getSessions' || method === 'Authentication.getSessions') {
      const { providerId, scopes, options } = params;
      return await this.invokeProvider('Authentication', providerId, 'getSessions', scopes || [], options || {});
    }
    if (method === 'authentication.createSession' || method === 'Authentication.createSession') {
      const { providerId, scopes, options } = params;
      return await this.invokeProvider('Authentication', providerId, 'createSession', scopes || [], options || {});
    }
    if (method === 'authentication.removeSession' || method === 'Authentication.removeSession') {
      const { providerId, sessionId } = params;
      return await this.invokeProvider('Authentication', providerId, 'removeSession', sessionId);
    }

    // --- Comments ---

    if (method === 'comments.provideCommentingRanges') {
      const { controllerId, providerId } = params;
      return await withDocAndToken((doc, token) =>
        this.invokeProvider('CommentController', controllerId || providerId, 'provideCommentingRanges', doc, token)
      );
    }
    if (method === 'comments.handleReaction') {
      const { controllerId, providerId, comment, reaction } = params;
      return await this.invokeProvider('CommentController', controllerId || providerId, 'reactionHandler', comment, reaction);
    }

    // --- Window: Custom Editors, Providers, PTY, WebviewView, TreeView ---

    if (method === 'window.openCustomDocument' || method === 'CustomEditor.openCustomDocument') {
      const { providerId, viewType, uri, openContext } = params;
      const id = providerId || viewType;
      const parsedUri = parseCustomEditorUri(uri);
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        const doc = await this.invokeProvider('CustomEditor', id, 'openCustomDocument', parsedUri, openContext || {}, token);
        bridgeState.customDocuments.set(`${id}:${parsedUri.toString()}`, doc);
        return doc || { uri: parsedUri.toString(), opened: true };
      } finally {
        cleanup();
      }
    }
    if (
      method === 'window.resolveCustomEditor' ||
      method === 'CustomEditor.resolveCustomEditor' ||
      method === 'CustomEditor.resolveCustomTextEditor'
    ) {
      const {
        providerId,
        viewType,
        uri,
        panelId,
        title,
        options,
        text,
        version,
        languageId,
      } = params;
      const id = providerId || viewType;
      const proxy = findRegisteredProvider('CustomEditor', id);
      if (!proxy || !proxy.provider) {
        throw new Error(`Provider not found: CustomEditor:${id}`);
      }
      const parsedUri = parseCustomEditorUri(uri);
      const docKey = `${id}:${parsedUri.toString()}`;
      let doc = bridgeState.customDocuments.get(docKey);
      if (!doc) {
        doc = await resolveTextDocumentProxy({ uri: parsedUri, text, version, languageId });
      }
      const resolvedPanelId = panelId || `custom_editor_${bridgeState.nextId++}`;
      const resolvedViewType = viewType || id;
      const resolvedTitle = title || parsedUri.fsPath || resolvedViewType;
      const resolvedOptions =
        options || (proxy.metadata && proxy.metadata.webviewOptions) || {};
      const webviewPanel = this.createWebviewPanelProxy(
        resolvedPanelId,
        resolvedViewType,
        resolvedTitle,
        resolvedOptions
      );

      let methodName = 'resolveCustomEditor';
      if (method === 'CustomEditor.resolveCustomTextEditor') {
        methodName = 'resolveCustomTextEditor';
      } else if (method === 'CustomEditor.resolveCustomEditor') {
        methodName = 'resolveCustomEditor';
      } else if (
        bridgeState.customDocuments.has(docKey) &&
        typeof proxy.provider.resolveCustomEditor === 'function'
      ) {
        methodName = 'resolveCustomEditor';
      } else if (typeof proxy.provider.resolveCustomTextEditor === 'function') {
        methodName = 'resolveCustomTextEditor';
      }

      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        await this.invokeProvider('CustomEditor', id, methodName, doc, webviewPanel, token);
        return {
          resolved: true,
          panelId: webviewPanel.id,
          viewType: resolvedViewType,
          html: webviewPanel.webview.html,
        };
      } finally {
        cleanup();
      }
    }
    if (method === 'window.saveCustomDocument' || method === 'CustomEditor.saveCustomDocument') {
      const { providerId, viewType, uri } = params;
      const id = providerId || viewType;
      const parsedUri = parseCustomEditorUri(uri);
      const doc = bridgeState.customDocuments.get(`${id}:${parsedUri.toString()}`) || { uri: parsedUri };
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CustomEditor', id, 'saveCustomDocument', doc, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.saveCustomDocumentAs' || method === 'CustomEditor.saveCustomDocumentAs') {
      const { providerId, viewType, uri, destination, targetResource } = params;
      const id = providerId || viewType;
      const parsedUri = parseCustomEditorUri(uri);
      const destUri = parseCustomEditorUri(destination || targetResource);
      const doc = bridgeState.customDocuments.get(`${id}:${parsedUri.toString()}`) || { uri: parsedUri };
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CustomEditor', id, 'saveCustomDocumentAs', doc, destUri, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.revertCustomDocument' || method === 'CustomEditor.revertCustomDocument') {
      const { providerId, viewType, uri } = params;
      const id = providerId || viewType;
      const parsedUri = parseCustomEditorUri(uri);
      const doc = bridgeState.customDocuments.get(`${id}:${parsedUri.toString()}`) || { uri: parsedUri };
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CustomEditor', id, 'revertCustomDocument', doc, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.backupCustomDocument' || method === 'CustomEditor.backupCustomDocument') {
      const { providerId, viewType, uri, context } = params;
      const id = providerId || viewType;
      const parsedUri = parseCustomEditorUri(uri);
      const doc = bridgeState.customDocuments.get(`${id}:${parsedUri.toString()}`) || { uri: parsedUri };
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('CustomEditor', id, 'backupCustomDocument', doc, context || {}, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.closeCustomDocument' || method === 'CustomEditor.closeCustomDocument') {
      const { providerId, viewType, uri } = params;
      const id = providerId || viewType;
      const parsedUri = parseCustomEditorUri(uri);
      const docKey = `${id}:${parsedUri.toString()}`;
      const doc = bridgeState.customDocuments.get(docKey);
      bridgeState.customDocuments.delete(docKey);
      if (doc && typeof doc.dispose === 'function') {
        doc.dispose();
      }
      return { closed: true, uri: parsedUri.toString() };
    }
    if (method === 'window.handleUri') {
      const { providerId, uri } = params;
      const parsedUri = parseCustomEditorUri(uri);
      if (providerId) {
        return await this.invokeProvider('UriHandler', providerId, 'handleUri', parsedUri);
      }
      const handlers = findAllRegisteredProviders('UriHandler');
      for (const h of handlers) {
        if (h && h.provider && typeof h.provider.handleUri === 'function') {
          await h.provider.handleUri(parsedUri);
        }
      }
      return { handled: handlers.length > 0 };
    }
    if (method === 'window.provideTerminalLinks') {
      const { providerId, context } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TerminalLinkProvider', providerId, 'provideTerminalLinks', context || {}, token);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.handleTerminalLink') {
      const { providerId, link } = params;
      return await this.invokeProvider('TerminalLinkProvider', providerId, 'handleTerminalLink', link);
    }
    if (method === 'window.provideTerminalProfile') {
      const { providerId, id } = params;
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        return await this.invokeProvider('TerminalProfileProvider', providerId || id, 'provideTerminalProfile', token);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.provideFileDecoration') {
      const { providerId, uri } = params;
      const parsedUri = parseCustomEditorUri(uri);
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        if (providerId) {
          return await this.invokeProvider('FileDecorationProvider', providerId, 'provideFileDecoration', parsedUri, token);
        }
        const providers = findAllRegisteredProviders('FileDecorationProvider');
        for (const p of providers) {
          if (p && p.provider && typeof p.provider.provideFileDecoration === 'function') {
            const res = await p.provider.provideFileDecoration(parsedUri, token);
            if (res) return res;
          }
        }
        return null;
      } finally {
        cleanup();
      }
    }
    if (method === 'window.deserializeWebviewPanel') {
      const { viewType, panelId, title, options, state } = params;
      const panel = this.createWebviewPanelProxy(
        panelId || `webview_restored_${bridgeState.nextId++}`,
        viewType,
        title || viewType,
        options || {}
      );
      await this.invokeProvider('WebviewPanelSerializer', viewType, 'deserializeWebviewPanel', panel, state);
      return {
        deserialized: true,
        panelId: panel.id,
        html: panel.webview.html,
      };
    }
    if (
      method === 'window.ptyOpen' ||
      method === 'window.ptyClose' ||
      method === 'window.ptyHandleInput' ||
      method === 'window.ptySetDimensions'
    ) {
      const win = require('./vscode-api/window');
      return await win._handlePtyRequest(method, params || {});
    }
    if (
      method === 'treeView.getChildren' ||
      method === 'TreeDataProvider.getChildren' ||
      method === 'TreeData.getChildren'
    ) {
      const id = params.providerId || params.viewId || params.id;
      const proxy = findRegisteredProvider('TreeDataProvider', id) || findRegisteredProvider('TreeData', id);
      if (!proxy || !proxy.provider) {
        throw new Error(`Provider not found: TreeDataProvider:${id}`);
      }
      if (typeof proxy.provider.getChildren !== 'function') {
        throw new Error(`Provider TreeDataProvider:${id} does not implement method getChildren`);
      }
      let element = params.element;
      if (element === null || element === undefined) {
        element = undefined;
      } else if (typeof element === 'string') {
        const cached = bridgeState.treeElements.get(`${id}:${element}`);
        if (cached !== undefined) {
          element = cached;
        }
      }
      const children = await proxy.provider.getChildren(element);
      if (!Array.isArray(children)) {
        return [];
      }
      const normalized = [];
      for (const child of children) {
        const treeItem = typeof proxy.provider.getTreeItem === 'function'
          ? await proxy.provider.getTreeItem(child)
          : child;
        normalized.push(normalizeTreeItem(id, child, treeItem));
      }
      return normalized;
    }
    if (
      method === 'treeView.getTreeItem' ||
      method === 'TreeDataProvider.getTreeItem' ||
      method === 'TreeData.getTreeItem'
    ) {
      const id = params.providerId || params.viewId || params.id;
      const proxy = findRegisteredProvider('TreeDataProvider', id) || findRegisteredProvider('TreeData', id);
      if (!proxy || !proxy.provider) {
        throw new Error(`Provider not found: TreeDataProvider:${id}`);
      }
      if (typeof proxy.provider.getTreeItem !== 'function') {
        throw new Error(`Provider TreeDataProvider:${id} does not implement method getTreeItem`);
      }
      let element = params.element;
      if (typeof element === 'string') {
        const cached = bridgeState.treeElements.get(`${id}:${element}`);
        if (cached !== undefined) {
          element = cached;
        }
      }
      const treeItem = await proxy.provider.getTreeItem(element);
      return normalizeTreeItem(id, element, treeItem);
    }
    if (
      method === 'treeView.getParent' ||
      method === 'TreeDataProvider.getParent' ||
      method === 'TreeData.getParent'
    ) {
      const id = params.providerId || params.viewId || params.id;
      const proxy = findRegisteredProvider('TreeDataProvider', id) || findRegisteredProvider('TreeData', id);
      if (!proxy || !proxy.provider || typeof proxy.provider.getParent !== 'function') {
        return null;
      }
      let element = params.element;
      if (typeof element === 'string') {
        const cached = bridgeState.treeElements.get(`${id}:${element}`);
        if (cached !== undefined) {
          element = cached;
        }
      }
      const parent = await proxy.provider.getParent(element);
      if (parent === undefined || parent === null) {
        return null;
      }
      const treeItem = typeof proxy.provider.getTreeItem === 'function'
        ? await proxy.provider.getTreeItem(parent)
        : parent;
      return normalizeTreeItem(id, parent, treeItem);
    }
    if (
      method === 'treeView.resolveTreeItem' ||
      method === 'TreeDataProvider.resolveTreeItem' ||
      method === 'TreeData.resolveTreeItem'
    ) {
      const id = params.providerId || params.viewId || params.id;
      const proxy = findRegisteredProvider('TreeDataProvider', id) || findRegisteredProvider('TreeData', id);
      if (!proxy || !proxy.provider) {
        throw new Error(`Provider not found: TreeDataProvider:${id}`);
      }
      let element = params.element;
      if (typeof element === 'string') {
        const cached = bridgeState.treeElements.get(`${id}:${element}`);
        if (cached !== undefined) {
          element = cached;
        }
      }
      const item = params.item || (typeof proxy.provider.getTreeItem === 'function'
        ? await proxy.provider.getTreeItem(element)
        : element);
      const { token, cleanup } = createRpcCancellationToken(params);
      try {
        if (typeof proxy.provider.resolveTreeItem === 'function') {
          const resolved = await proxy.provider.resolveTreeItem(item, element, token);
          return normalizeTreeItem(id, element, resolved || item);
        }
        return normalizeTreeItem(id, element, item);
      } finally {
        cleanup();
      }
    }
    if (method === 'window.validateInput') {
      const { clientId, value } = params || {};
      const validator = clientId ? bridgeState.inputValidators.get(clientId) : null;
      if (typeof validator !== 'function') {
        return null;
      }
      const res = await validator(value);
      return res === undefined ? null : res;
    }
    if (typeof method === 'string' && method.startsWith('vfs.')) {
      const ws = require('./vscode-api/workspace');
      return await ws._dispatchVfsRequest(method, params || {});
    }
    if (method === 'workspace.willSaveTextDocument') {
      const ws = require('./vscode-api/workspace');
      return await ws._dispatchWillSaveTextDocument(params || {});
    }
    if (
      method === 'workspace.willCreateFiles' ||
      method === 'workspace.willDeleteFiles' ||
      method === 'workspace.willRenameFiles'
    ) {
      const ws = require('./vscode-api/workspace');
      return await ws._dispatchWillFileOp(method, params || {});
    }
    if (method === 'window.resolveWebviewView') {
      const win = require('./vscode-api/window');
      return await win._resolveWebviewView(params || {});
    }
    if (method === 'treeView.handleDrag') {
      const win = require('./vscode-api/window');
      return await win._handleTreeDrag(params || {});
    }
    if (method === 'treeView.handleDrop') {
      const win = require('./vscode-api/window');
      return await win._handleTreeDrop(params || {});
    }
    if (method === 'extensions.activate') {
      const envApi = require('./vscode-api/env');
      const targetId = params && (params.id || params.extensionId);
      if (!targetId || typeof targetId !== 'string') {
        const err = new Error('Missing extension id');
        err.code = 'INVALID_PARAMS';
        throw err;
      }
      if (typeof envApi._activateExtensionFromHost === 'function') {
        return await envApi._activateExtensionFromHost(params);
      }
      return { activated: false, id: targetId };
    }
    if (method === 'extensions.deactivate') {
      const envApi = require('./vscode-api/env');
      const targetId = params && (params.id || params.extensionId);
      if (!targetId || typeof targetId !== 'string') {
        const err = new Error('Missing extension id');
        err.code = 'INVALID_PARAMS';
        throw err;
      }
      return await envApi._deactivateExtension(targetId, params || {});
    }
    if (method === 'extensions.deactivateAll' || method === 'extHost.shutdown') {
      const envApi = require('./vscode-api/env');
      return await envApi._deactivateAllExtensions(params || {});
    }
    if (method === 'commands.executeCommand') {
      const { command, args } = params || {};
      const entry = command ? bridgeState.commandHandlers.get(command) : undefined;
      const handler = typeof entry === 'function' ? entry : (entry && entry.handler);
      if (typeof handler !== 'function') {
        const err = new Error(`Command not found in extension host: ${command}`);
        err.code = 'COMMAND_NOT_FOUND';
        throw err;
      }
      const argList = Array.isArray(args)
        ? args
        : (args !== undefined && args !== null ? [args] : []);
      return await handler(...argList);
    }
    throw new Error(`Unknown incoming method: ${method}`);
  },

  // Invoke a method on a registered provider proxy (called from Rust Core)
  async invokeProvider(type, id, method, ...args) {
    const key = `${type}:${id}`;
    const proxy = findRegisteredProvider(type, id);
    if (!proxy || !proxy.provider) {
      throw new Error(`Provider not found: ${key}`);
    }
    if (typeof proxy.provider[method] !== 'function') {
      throw new Error(`Provider ${key} does not implement method ${method}`);
    }
    return await proxy.provider[method](...args);
  },
};

module.exports = rpc;

if (typeof require === 'function' && typeof module !== 'undefined' && require.main === module) {
  rpc.installVscodeModuleHook();
  require('./vscode-api/index');
  rpc.startStdioTransport();
  const cliScript = typeof process !== 'undefined' && Array.isArray(process.argv)
    ? process.argv.slice(2).find((arg) => arg && !arg.startsWith('-'))
    : null;
  if (cliScript) {
    require(require('path').resolve(cliScript));
  }
}
