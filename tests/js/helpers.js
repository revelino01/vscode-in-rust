'use strict';

const fs = require('fs');
const Module = require('module');
const path = require('path');

const originalResolveFilename = Module._resolveFilename;
const hadInitialDeno = Object.prototype.hasOwnProperty.call(globalThis, 'Deno');
const initialDenoDescriptor = hadInitialDeno
  ? Object.getOwnPropertyDescriptor(globalThis, 'Deno')
  : null;
const RPC_BRIDGE_STATE_SYMBOL = Symbol.for('rustcode.rpcBridgeState');
let activeHookState = null;

function repoRoot() {
  return path.resolve(__dirname, '..', '..');
}

function extHostDir() {
  return path.join(repoRoot(), 'ext-host-js');
}

const REPO_ROOT = repoRoot();
const EXT_HOST_JS_DIR = extHostDir();

function restoreInitialDeno() {
  if (hadInitialDeno && initialDenoDescriptor) {
    Object.defineProperty(globalThis, 'Deno', initialDenoDescriptor);
  } else {
    delete globalThis.Deno;
  }
}

function resetRpcBridgeState() {
  const state = globalThis[RPC_BRIDGE_STATE_SYMBOL];
  if (state && typeof state === 'object') {
    const transport = state.stdioTransport;
    if (transport && typeof transport === 'object') {
      try {
        if (typeof transport.stop === 'function') {
          transport.stop();
        } else if (typeof transport.close === 'function') {
          transport.close();
        }
      } catch (_) {
        // Best-effort transport shutdown during test teardown
      }
    }
    if (typeof state.stop === 'function') {
      try {
        state.stop();
      } catch (_) {
        // Best-effort state shutdown during test teardown
      }
    }
  }
  delete globalThis[RPC_BRIDGE_STATE_SYMBOL];
}

function normalizeForCompare(p) {
  const resolved = path.resolve(p);
  return process.platform === 'win32' ? resolved.toLowerCase() : resolved;
}

function isPathInside(targetPath, parentDir) {
  if (!targetPath || !parentDir) {
    return false;
  }
  const rel = path.relative(normalizeForCompare(parentDir), normalizeForCompare(targetPath));
  return rel === '' || (!rel.startsWith('..') && !path.isAbsolute(rel));
}

function clearExtHostCache() {
  resetRpcBridgeState();
  const hostDir = extHostDir();
  for (const key of Object.keys(require.cache)) {
    if (isPathInside(key, hostDir)) {
      delete require.cache[key];
    }
  }
}

function restoreRequireHook() {
  Module._resolveFilename = originalResolveFilename;
  activeHookState = null;
  restoreInitialDeno();
  resetRpcBridgeState();
}

function resolveNodeCompatMapping(request, nodeCompat) {
  if (!nodeCompat) {
    return null;
  }
  const cleanName = request.startsWith('node:') ? request.slice('node:'.length) : request;
  if (!/^[a-zA-Z0-9_-]+$/.test(cleanName)) {
    return null;
  }

  if (nodeCompat === true) {
    const candidate = path.join(extHostDir(), 'node-compat', `${cleanName}.js`);
    return fs.existsSync(candidate) ? candidate : null;
  }

  if (Array.isArray(nodeCompat)) {
    if (!nodeCompat.includes(cleanName) && !nodeCompat.includes(request)) {
      return null;
    }
    const candidate = path.join(extHostDir(), 'node-compat', `${cleanName}.js`);
    return fs.existsSync(candidate) ? candidate : null;
  }

  if (typeof nodeCompat === 'object') {
    const entry = nodeCompat[request] !== undefined ? nodeCompat[request] : nodeCompat[cleanName];
    if (entry === true) {
      const candidate = path.join(extHostDir(), 'node-compat', `${cleanName}.js`);
      return fs.existsSync(candidate) ? candidate : null;
    }
    if (typeof entry === 'string') {
      return path.resolve(entry);
    }
  }

  return null;
}

function installRequireHook({ scopedExtDir = null, nodeCompat = null } = {}) {
  const vscodeEntry = path.join(extHostDir(), 'vscode-api', 'index.js');
  activeHookState = {
    vscodeEntry,
    scopedExtDir: scopedExtDir ? path.resolve(scopedExtDir) : null,
    nodeCompat,
  };

  Module._resolveFilename = function patchedResolveFilename(request, parent, isMain, options) {
    if (request === 'vscode') {
      return activeHookState.vscodeEntry;
    }

    if (activeHookState && activeHookState.nodeCompat) {
      const parentFile = parent && parent.filename ? parent.filename : null;
      const inScopedExt =
        activeHookState.scopedExtDir && parentFile && isPathInside(parentFile, activeHookState.scopedExtDir);
      const inExtHost = parentFile && isPathInside(parentFile, extHostDir());
      if (inScopedExt || inExtHost || !activeHookState.scopedExtDir) {
        const mapped = resolveNodeCompatMapping(request, activeHookState.nodeCompat);
        if (mapped) {
          return mapped;
        }
      }
    }

    return originalResolveFilename.call(this, request, parent, isMain, options);
  };
}

function loadExtHost({ denoOps, mockRpc } = {}) {
  clearExtHostCache();
  restoreInitialDeno();

  if (denoOps === null) {
    delete globalThis.Deno;
  } else if (denoOps !== undefined) {
    globalThis.Deno = { core: { ops: denoOps } };
  } else if (typeof mockRpc === 'function') {
    globalThis.Deno = {
      core: {
        ops: {
          op_rpc_call: async (method, rawParams) => {
            const params = rawParams ? JSON.parse(rawParams) : {};
            const res = await mockRpc(method, params);
            return JSON.stringify(res === undefined ? null : res);
          },
          op_rpc_call_sync: (method, rawParams) => {
            const params = rawParams ? JSON.parse(rawParams) : {};
            const res = mockRpc(method, params);
            if (res && typeof res.then === 'function') {
              throw new Error(
                `mockRpc returned a Promise for synchronous RPC call '${method}'. Remove 'async' from mockRpc or return a synchronous value.`
              );
            }
            return JSON.stringify(res === undefined ? null : res);
          },
        },
      },
    };
  }

  try {
    installRequireHook();

    const rpc = require(path.join(extHostDir(), 'rpc-bridge.js'));

    if (mockRpc && typeof mockRpc === 'object') {
      if (typeof mockRpc.call === 'function') {
        rpc.call = mockRpc.call;
      }
      if (typeof mockRpc.callSync === 'function') {
        rpc.callSync = mockRpc.callSync;
      }
    }

    const vscode = require(path.join(extHostDir(), 'vscode-api', 'index.js'));

    return {
      vscode,
      rpc,
      restore: restoreRequireHook,
    };
  } catch (err) {
    restoreRequireHook();
    throw err;
  }
}

function loadExtension(extDir, { nodeCompat = null, denoOps, mockRpc, fresh = true } = {}) {
  const resolvedDir = path.resolve(extDir);
  const manifestPath = path.join(resolvedDir, 'package.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  const mainRel = manifest.main || './extension.js';
  const entryPath = path.resolve(resolvedDir, mainRel);

  try {
    let host = null;
    if (denoOps !== undefined || mockRpc !== undefined || fresh) {
      host = loadExtHost({ denoOps, mockRpc });
    }

    installRequireHook({ scopedExtDir: resolvedDir, nodeCompat });

    if (fresh) {
      for (const key of Object.keys(require.cache)) {
        if (isPathInside(key, resolvedDir)) {
          delete require.cache[key];
        }
      }
    }

    const exports = require(entryPath);
    return {
      manifest,
      exports,
      extensionPath: resolvedDir,
      entryPath,
      vscode: host ? host.vscode : require(path.join(extHostDir(), 'vscode-api', 'index.js')),
      rpc: host ? host.rpc : require(path.join(extHostDir(), 'rpc-bridge.js')),
      restore: restoreRequireHook,
    };
  } catch (err) {
    restoreRequireHook();
    throw err;
  }
}

function freshVscode(env = {}) {
  const saved = {};
  for (const [k, v] of Object.entries(env)) {
    saved[k] = process.env[k];
    if (v === undefined) {
      delete process.env[k];
    } else {
      process.env[k] = v;
    }
  }
  try {
    const apiDir = path.join(extHostDir(), 'vscode-api');
    for (const key of Object.keys(require.cache)) {
      if (isPathInside(key, apiDir)) {
        delete require.cache[key];
      }
    }
    return require(path.join(apiDir, 'index.js'));
  } finally {
    for (const [k, v] of Object.entries(saved)) {
      if (v === undefined) {
        delete process.env[k];
      } else {
        process.env[k] = v;
      }
    }
  }
}

function loadNodeCompat(name) {
  const modPath = path.join(extHostDir(), 'node-compat', `${name}.js`);
  delete require.cache[require.resolve(modPath)];
  return require(modPath);
}

module.exports = {
  REPO_ROOT,
  EXT_HOST_JS_DIR,
  repoRoot,
  extHostDir,
  clearExtHostCache,
  restoreRequireHook,
  loadExtHost,
  loadExtension,
  freshVscode,
  loadNodeCompat,
};
