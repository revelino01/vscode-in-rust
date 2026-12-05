// vscode.workspace API implementation

const rpc = require('../rpc-bridge');
const {
  Uri,
  Position,
  Range,
  Disposable,
  EventEmitter,
  FileType,
  FileSystemError,
  EndOfLine,
  TextDocumentSaveReason,
} = require('./types');

const _fsProviders = new Map();
const _contentProviders = new Map();
const _fileSystemWatchers = new Map();
const _openNotebooks = new Map();

let nextWatcherId = 1;

// Default VS Code word regex built via string so JS static delimiter checks never trip on regex literals.
const DEFAULT_WORD_PATTERN_SRC = '(-?\\d*\\.\\d\\w*)|([^`~!@#%^&*()\\-=+\\[{\\]}\\\\\\|;:\'",.<>/?\\s]+)';

function hasOwn(obj, key) {
  return Object.prototype.hasOwnProperty.call(obj, key);
}

function hasUriScheme(str) {
  const colonIdx = str.indexOf(':');
  // Single-letter prefixes (e.g. `C:\...` or `C:/...`) are Windows drive paths, not URI schemes.
  if (colonIdx <= 1) {
    return false;
  }
  const scheme = str.slice(0, colonIdx);
  for (let i = 0; i < scheme.length; i++) {
    const ch = scheme.charCodeAt(i);
    const isAlpha = (ch >= 65 && ch <= 90) || (ch >= 97 && ch <= 122);
    const isDigit = ch >= 48 && ch <= 57;
    const isExtra = ch === 43 || ch === 45 || ch === 46;
    if (i === 0 ? !isAlpha : !(isAlpha || isDigit || isExtra)) {
      return false;
    }
  }
  return true;
}

function uriFromInput(input) {
  if (!input) {
    return Uri.file('');
  }
  if (input instanceof Uri) {
    return input;
  }
  if (typeof input === 'string') {
    return hasUriScheme(input) ? Uri.parse(input) : Uri.file(input);
  }
  if (typeof input === 'object' && typeof input.scheme === 'string') {
    return Uri.from(input);
  }
  if (typeof input.toString === 'function') {
    const s = input.toString();
    return hasUriScheme(s) ? Uri.parse(s) : Uri.file(s);
  }
  return Uri.file(String(input));
}

function normalizePathForCompare(rawPath) {
  if (typeof rawPath !== 'string' || !rawPath) {
    return '';
  }
  let slash = rawPath.split('\\').join('/');
  if (slash.length > 1 && !/^[A-Za-z]:\/$/.test(slash)) {
    slash = slash.replace(/\/+$/, '');
  }
  const isWinPath = /^[A-Za-z]:(\/|$)/.test(slash) || slash.startsWith('//');
  return isWinPath ? slash.toLowerCase() : slash;
}

function canonicalDocKey(uriLike) {
  const uri = uriFromInput(uriLike);
  if (uri.scheme === 'untitled') {
    const name = uri.path.replace(/^\/+/, '');
    return `untitled:${name}`;
  }
  if (uri.scheme === 'file') {
    return `file:${normalizePathForCompare(uri.fsPath || uri.path)}`;
  }
  return uri.toString();
}

function pathStartsWithNormalized(targetNorm, baseNorm) {
  if (!targetNorm || !baseNorm) {
    return false;
  }
  if (targetNorm === baseNorm) {
    return true;
  }
  if (baseNorm === '/' || /^[a-z]:\/$/.test(baseNorm)) {
    return targetNorm.startsWith(baseNorm);
  }
  return targetNorm.startsWith(baseNorm + '/');
}

function traverseConfigSection(root, section) {
  if (!root || typeof root !== 'object') {
    return undefined;
  }
  if (!section) {
    return root;
  }
  if (hasOwn(root, section)) {
    return root[section];
  }
  const parts = section.split('.');
  let cur = root;
  for (let i = 0; i < parts.length; i++) {
    if (!cur || typeof cur !== 'object') {
      return undefined;
    }
    if (hasOwn(cur, parts[i])) {
      cur = cur[parts[i]];
      if (i === parts.length - 1) {
        return cur;
      }
    } else {
      const rem = parts.slice(i).join('.');
      if (hasOwn(cur, rem)) {
        return cur[rem];
      }
      return undefined;
    }
  }
  return undefined;
}

function isUnsafeConfigKey(key) {
  return key === '__proto__' || key === 'constructor' || key === 'prototype';
}

function setNestedConfigValue(root, path, value) {
  if (!root || typeof root !== 'object' || !path) {
    return;
  }
  const parts = path.split('.');
  if (parts.some(isUnsafeConfigKey)) {
    return;
  }
  let cur = root;
  for (let i = 0; i < parts.length - 1; i++) {
    const k = parts[i];
    if (!hasOwn(cur, k) || !cur[k] || typeof cur[k] !== 'object' || Array.isArray(cur[k])) {
      cur[k] = {};
    }
    cur = cur[k];
  }
  cur[parts[parts.length - 1]] = value;
}

function deleteNestedConfigValue(root, path) {
  if (!root || typeof root !== 'object' || !path) {
    return;
  }
  const parts = path.split('.');
  if (isUnsafeConfigKey(path) || parts.some(isUnsafeConfigKey)) {
    return;
  }
  if (hasOwn(root, path)) {
    delete root[path];
  }
  let cur = root;
  for (let i = 0; i < parts.length - 1; i++) {
    const k = parts[i];
    if (!cur || typeof cur !== 'object' || !hasOwn(cur, k)) return;
    cur = cur[k];
  }
  const leaf = parts[parts.length - 1];
  if (cur && typeof cur === 'object' && hasOwn(cur, leaf)) {
    delete cur[leaf];
  }
}

function deepMergeConfig(target, src) {
  if (!src || typeof src !== 'object' || Array.isArray(src)) {
    return src;
  }
  const out = {};
  if (target && typeof target === 'object' && !Array.isArray(target)) {
    for (const key of Object.keys(target)) {
      if (isUnsafeConfigKey(key)) {
        continue;
      }
      out[key] = target[key];
    }
  }
  for (const key of Object.keys(src)) {
    if (isUnsafeConfigKey(key)) {
      continue;
    }
    const val = src[key];
    if (val && typeof val === 'object' && !Array.isArray(val)) {
      const existing = hasOwn(out, key) && out[key] && typeof out[key] === 'object' && !Array.isArray(out[key])
        ? out[key]
        : {};
      out[key] = deepMergeConfig(existing, val);
    } else {
      out[key] = val;
    }
  }
  return out;
}

function expandDottedConfigObject(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return {};
  }
  const out = {};
  for (const [key, val] of Object.entries(raw)) {
    if (isUnsafeConfigKey(key)) {
      continue;
    }
    if (key.startsWith('[') && key.endsWith(']') && val && typeof val === 'object' && !Array.isArray(val)) {
      const expandedBlock = expandDottedConfigObject(val);
      out[key] = hasOwn(out, key) && out[key] && typeof out[key] === 'object' && !Array.isArray(out[key])
        ? deepMergeConfig(out[key], expandedBlock)
        : expandedBlock;
      continue;
    }
    const normalizedVal = val && typeof val === 'object' && !Array.isArray(val)
      ? expandDottedConfigObject(val)
      : val;
    if (key.indexOf('.') !== -1) {
      const parts = key.split('.');
      if (parts.some(isUnsafeConfigKey)) {
        continue;
      }
      let cur = out;
      for (let i = 0; i < parts.length - 1; i++) {
        const seg = parts[i];
        if (!hasOwn(cur, seg) || !cur[seg] || typeof cur[seg] !== 'object' || Array.isArray(cur[seg])) {
          cur[seg] = {};
        }
        cur = cur[seg];
      }
      const leaf = parts[parts.length - 1];
      if (
        normalizedVal &&
        typeof normalizedVal === 'object' &&
        !Array.isArray(normalizedVal) &&
        hasOwn(cur, leaf) &&
        cur[leaf] &&
        typeof cur[leaf] === 'object' &&
        !Array.isArray(cur[leaf])
      ) {
        cur[leaf] = deepMergeConfig(cur[leaf], normalizedVal);
      } else {
        cur[leaf] = normalizedVal;
      }
    } else if (
      normalizedVal &&
      typeof normalizedVal === 'object' &&
      !Array.isArray(normalizedVal) &&
      hasOwn(out, key) &&
      out[key] &&
      typeof out[key] === 'object' &&
      !Array.isArray(out[key])
    ) {
      out[key] = deepMergeConfig(out[key], normalizedVal);
    } else {
      out[key] = normalizedVal;
    }
  }
  return out;
}

function registerExtensionConfigDefaults(packageJSON) {
  if (!packageJSON || typeof packageJSON !== 'object') {
    return;
  }
  const contributes = packageJSON.contributes;
  if (!contributes || typeof contributes !== 'object') {
    return;
  }
  const extracted = Object.create(null);
  const cfg = contributes.configuration;
  const schemas = Array.isArray(cfg) ? cfg : (cfg && typeof cfg === 'object' ? [cfg] : []);
  for (const schema of schemas) {
    if (!schema || typeof schema !== 'object' || !schema.properties || typeof schema.properties !== 'object') {
      continue;
    }
    for (const [propKey, propDef] of Object.entries(schema.properties)) {
      if (isUnsafeConfigKey(propKey) || propKey.split('.').some(isUnsafeConfigKey)) {
        continue;
      }
      if (propDef && typeof propDef === 'object' && hasOwn(propDef, 'default')) {
        extracted[propKey] = propDef.default;
      }
    }
  }
  if (contributes.configurationDefaults && typeof contributes.configurationDefaults === 'object') {
    for (const [k, v] of Object.entries(contributes.configurationDefaults)) {
      if (isUnsafeConfigKey(k) || k.split('.').some(isUnsafeConfigKey)) {
        continue;
      }
      extracted[k] = v;
    }
  }
  if (Object.keys(extracted).length === 0) {
    return;
  }
  const expanded = expandDottedConfigObject(extracted);
  _configCache.extensionDefaults = deepMergeConfig(_configCache.extensionDefaults || {}, expanded);
}

const _configCache = {
  root: {},
  defaults: null,
  extensionDefaults: {},
  global: null,
  workspace: null,
  folders: new Map(), // normFsPath -> object
};

let _workspaceFolders = [];
let _workspaceFile = undefined;
let _isWorkspaceTrusted = true;
const _openDocuments = new Map();

const _onDidChangeWorkspaceFolders = new EventEmitter();
const _onDidGrantWorkspaceTrust = new EventEmitter();
const _onDidChangeConfiguration = new EventEmitter();
const _onDidOpenTextDocument = new EventEmitter();
const _onDidChangeTextDocument = new EventEmitter();
const _onDidSaveTextDocument = new EventEmitter();
const _onDidCloseTextDocument = new EventEmitter();
const _onDidCreateFiles = new EventEmitter();
const _onDidDeleteFiles = new EventEmitter();
const _onDidRenameFiles = new EventEmitter();
const _onDidOpenNotebookDocument = new EventEmitter();
const _onDidCloseNotebookDocument = new EventEmitter();
const _onDidChangeNotebookDocument = new EventEmitter();
const _onDidSaveNotebookDocument = new EventEmitter();

// Keep track of raw will-listeners so we can collect waitUntil() promises reliably.
const _willSaveListeners = new Set();
const _willCreateListeners = new Set();
const _willDeleteListeners = new Set();
const _willRenameListeners = new Set();

function makeWillEvent(listenerSet) {
  return function onWillEvent(listener, thisArgs, disposables) {
    const fn = thisArgs !== undefined && thisArgs !== null ? listener.bind(thisArgs) : listener;
    listenerSet.add(fn);
    const disp = new Disposable(() => {
      listenerSet.delete(fn);
    });
    if (Array.isArray(disposables)) {
      disposables.push(disp);
    }
    return disp;
  };
}

function normalizeWorkspaceFolder(raw, fallbackIdx = 0) {
  if (!raw || typeof raw !== 'object') {
    return null;
  }
  const uri = raw.uri ? uriFromInput(raw.uri) : Uri.file(raw.path || '');
  const idx = typeof raw.index === 'number' ? raw.index : fallbackIdx;
  const fsPath = uri.fsPath || raw.path || '';
  const parts = fsPath.replace(/[\\/]+$/, '').split(/[\\/]/);
  const name = (typeof raw.name === 'string' && raw.name) || parts[parts.length - 1] || fsPath;
  return { uri, name, index: idx };
}

function applyWorkspaceFoldersList(list) {
  if (!Array.isArray(list)) {
    return { added: [], removed: [] };
  }
  const next = list.map((f, i) => normalizeWorkspaceFolder(f, i)).filter(Boolean);
  const prev = _workspaceFolders;
  const prevKeys = new Set(prev.map(f => normalizePathForCompare(f.uri.fsPath || f.uri.path)));
  const nextKeys = new Set(next.map(f => normalizePathForCompare(f.uri.fsPath || f.uri.path)));
  const added = next.filter(f => !prevKeys.has(normalizePathForCompare(f.uri.fsPath || f.uri.path)));
  const removed = prev.filter(f => !nextKeys.has(normalizePathForCompare(f.uri.fsPath || f.uri.path)));
  _workspaceFolders = next;
  return { added, removed };
}

function resolveScopeFsPath(scope) {
  if (!scope) {
    return null;
  }
  if (typeof scope === 'string') {
    return uriFromInput(scope).fsPath;
  }
  if (scope instanceof Uri) {
    return scope.fsPath;
  }
  if (typeof scope === 'object') {
    if (scope.uri) {
      return uriFromInput(scope.uri).fsPath;
    }
    if (typeof scope.fsPath === 'string') {
      return scope.fsPath;
    }
    if (typeof scope.path === 'string') {
      return scope.path;
    }
  }
  return null;
}

function resolveScopeLanguageId(scope) {
  if (scope && typeof scope === 'object' && typeof scope.languageId === 'string' && scope.languageId) {
    return scope.languageId;
  }
  return null;
}

function findMatchingFolderConfig(scope) {
  const scopePath = resolveScopeFsPath(scope);
  if (!scopePath || _configCache.folders.size === 0) {
    return null;
  }
  const scopeNorm = normalizePathForCompare(scopePath);
  const matching = [];
  for (const [folderNorm, folderCfg] of _configCache.folders.entries()) {
    if (pathStartsWithNormalized(scopeNorm, folderNorm)) {
      matching.push([folderNorm, folderCfg]);
    }
  }
  if (matching.length === 0) return null;
  matching.sort((a, b) => a[0].length - b[0].length);
  let merged = {};
  for (const [, cfg] of matching) {
    merged = deepMergeConfig(merged, cfg);
  }
  return merged;
}

function lookupLanguageOverrideValue(layerObj, languageId, fullKey) {
  if (!layerObj || typeof layerObj !== 'object' || !languageId) {
    return undefined;
  }
  const blockKey = `[${languageId}]`;
  const block = layerObj[blockKey];
  if (!block || typeof block !== 'object') {
    return undefined;
  }
  return traverseConfigSection(block, fullKey);
}

function collectLanguageOverrideIds(fullKey) {
  const ids = new Set();
  const layers = [_configCache.defaults, _configCache.global, _configCache.workspace, _configCache.root];
  for (const cfg of _configCache.folders.values()) {
    layers.push(cfg);
  }
  for (const layer of layers) {
    if (!layer || typeof layer !== 'object') continue;
    for (const k of Object.keys(layer)) {
      if (k.startsWith('[') && k.endsWith(']') && k.length > 2) {
        const block = layer[k];
        if (block && typeof block === 'object' && traverseConfigSection(block, fullKey) !== undefined) {
          ids.add(k.slice(1, -1));
        }
      }
    }
  }
  return ids.size > 0 ? Array.from(ids) : undefined;
}

function getMergedConfigFromCache(section, scope) {
  let merged = _configCache.extensionDefaults && typeof _configCache.extensionDefaults === 'object'
    ? deepMergeConfig({}, _configCache.extensionDefaults)
    : {};
  if (_configCache.defaults && typeof _configCache.defaults === 'object') {
    merged = deepMergeConfig(merged, _configCache.defaults);
  }
  if (_configCache.root && typeof _configCache.root === 'object') {
    merged = deepMergeConfig(merged, _configCache.root);
  }
  const folderMerged = findMatchingFolderConfig(scope);
  if (folderMerged) {
    merged = deepMergeConfig(merged, folderMerged);
  }
  const langId = resolveScopeLanguageId(scope);
  if (langId) {
    const langBlock = merged[`[${langId}]`];
    if (langBlock && typeof langBlock === 'object') {
      merged = deepMergeConfig(merged, langBlock);
    }
  }
  if (!section) {
    return merged;
  }
  const sub = traverseConfigSection(merged, section);
  return sub && typeof sub === 'object' && !Array.isArray(sub) ? sub : {};
}

const RESERVED_CONFIG_PROPS = new Set([
  'get', 'has', 'inspect', 'update', '_section', '_data', '_scope', '_resolve',
  'constructor', 'toString', 'valueOf', 'toJSON', 'then',
]);

class WorkspaceConfiguration {
  constructor(section, data = {}, scope = undefined) {
    this._section = section;
    this._data = data && typeof data === 'object' ? data : {};
    this._scope = scope;
    return new Proxy(this, {
      get(target, prop, receiver) {
        if (typeof prop === 'symbol' || RESERVED_CONFIG_PROPS.has(prop) || prop in target) {
          const val = Reflect.get(target, prop, receiver);
          return typeof val === 'function' ? val.bind(target) : val;
        }
        const resolved = target._resolve(prop);
        return resolved.found ? resolved.value : undefined;
      },
      has(target, prop) {
        if (typeof prop === 'symbol' || prop in target) {
          return Reflect.has(target, prop);
        }
        return target._resolve(prop).found;
      },
      ownKeys(target) {
        const keys = new Set(Object.keys(target._data || {}));
        return Array.from(keys);
      },
      getOwnPropertyDescriptor(target, prop) {
        if (typeof prop === 'string' && target._data && hasOwn(target._data, prop)) {
          return {
            configurable: true,
            enumerable: true,
            writable: false,
            value: target._data[prop],
          };
        }
        return Reflect.getOwnPropertyDescriptor(target, prop);
      },
    });
  }

  _resolve(section) {
    if (!this._data || typeof this._data !== 'object' || typeof section !== 'string' || section.length === 0) {
      return { found: false, value: undefined };
    }
    if (hasOwn(this._data, section)) {
      return { found: true, value: this._data[section] };
    }
    if (section.indexOf('.') === -1) {
      return { found: false, value: undefined };
    }
    const parts = section.split('.');
    let cur = this._data;
    for (let i = 0; i < parts.length; i++) {
      if (!cur || typeof cur !== 'object') {
        return { found: false, value: undefined };
      }
      if (hasOwn(cur, parts[i])) {
        cur = cur[parts[i]];
        if (i === parts.length - 1) {
          return { found: true, value: cur };
        }
      } else {
        const remainder = parts.slice(i).join('.');
        if (hasOwn(cur, remainder)) {
          return { found: true, value: cur[remainder] };
        }
        return { found: false, value: undefined };
      }
    }
    return { found: false, value: undefined };
  }

  get(section, defaultValue) {
    const res = this._resolve(section);
    return res.found && res.value !== undefined ? res.value : defaultValue;
  }

  has(section) {
    const res = this._resolve(section);
    return Boolean(res.found && res.value !== undefined);
  }

  inspect(section) {
    const fullKey = (this._section && section) ? `${this._section}.${section}` : (this._section || section || '');
    if (rpc.hasSyncTransport()) {
      const remote = rpc.callSync('workspace.inspectConfiguration', {
        key: fullKey,
        scope: this._scope,
      });
      if (remote && typeof remote === 'object') {
        return remote;
      }
    }

    // Async-safe layered snapshot resolution (never relies on broken callSync in live Node stdio)
    const folderCfg = findMatchingFolderConfig(this._scope);
    const langId = resolveScopeLanguageId(this._scope);
    const mergedDefaults = _configCache.defaults !== null
      ? deepMergeConfig(_configCache.extensionDefaults || {}, _configCache.defaults)
      : (Object.keys(_configCache.extensionDefaults || {}).length > 0 ? _configCache.extensionDefaults : null);
    const hasLayered = mergedDefaults !== null || _configCache.global !== null || _configCache.workspace !== null;
    const defaultValue = mergedDefaults !== null
      ? traverseConfigSection(mergedDefaults, fullKey)
      : (!hasLayered ? this._resolve(section).value : undefined);
    const globalValue = _configCache.global !== null
      ? traverseConfigSection(_configCache.global, fullKey)
      : undefined;
    const workspaceValue = _configCache.workspace !== null
      ? traverseConfigSection(_configCache.workspace, fullKey)
      : undefined;
    const workspaceFolderValue = folderCfg
      ? traverseConfigSection(folderCfg, fullKey)
      : undefined;

    const result = {
      key: fullKey,
      defaultValue,
      globalValue,
      workspaceValue,
      workspaceFolderValue,
    };

    if (langId) {
      result.defaultLanguageValue = lookupLanguageOverrideValue(_configCache.defaults, langId, fullKey);
      result.globalLanguageValue = lookupLanguageOverrideValue(_configCache.global, langId, fullKey);
      result.workspaceLanguageValue = lookupLanguageOverrideValue(_configCache.workspace, langId, fullKey);
      result.workspaceFolderLanguageValue = lookupLanguageOverrideValue(folderCfg, langId, fullKey);
    }
    const languageIds = collectLanguageOverrideIds(fullKey);
    if (languageIds) {
      result.languageIds = languageIds;
    }
    return result;
  }

  async update(section, value, configurationTarget, overrideInLanguage) {
    const fullKey = (this._section && section) ? `${this._section}.${section}` : (this._section || section || '');
    const res = await rpc.call('workspace.updateConfiguration', {
      key: fullKey,
      value,
      target: configurationTarget,
      scope: this._scope,
      overrideInLanguage: Boolean(overrideInLanguage),
    });
    // Refresh local snapshot from Rust if live RPC responded, otherwise update local view directly
    if (res !== null && res !== undefined) {
      const refreshed = await rpc.call('workspace.getConfiguration', {
        section: this._section,
        scope: this._scope,
      });
      if (refreshed && typeof refreshed === 'object') {
        this._data = refreshed;
      }
      const refreshedRoot = await rpc.call('workspace.getConfiguration', {});
      if (refreshedRoot && typeof refreshedRoot === 'object') {
        _configCache.root = refreshedRoot;
      }
    } else if (section) {
      if (value === undefined) {
        deleteNestedConfigValue(this._data, section);
      } else {
        setNestedConfigValue(this._data, section, value);
      }
    }
    return res;
  }
}

class TextDocumentProxy {
  constructor(raw) {
    this.uri = typeof raw.uri === 'string' ? Uri.parse(raw.uri) : uriFromInput(raw.uri);
    this.fileName = raw.fileName || (this.uri ? this.uri.fsPath : '');
    this.languageId = raw.languageId || 'plaintext';
    this.version = typeof raw.version === 'number' ? raw.version : 1;
    this.isDirty = Boolean(raw.isDirty);
    this.isUntitled = Boolean(raw.isUntitled);
    this.isClosed = Boolean(raw.isClosed);
    this.text = typeof raw.text === 'string' ? raw.text : '';
    this.eol = raw.eol || (this.text.indexOf('\r\n') !== -1 ? EndOfLine.CRLF : EndOfLine.LF);
    this._rebuildLines();
    this.lineCount = typeof raw.lineCount === 'number' ? raw.lineCount : this._lines.length;
  }

  _rebuildLines() {
    this._lines = [];
    this._lineStarts = [];
    let start = 0;
    const len = this.text.length;
    for (let i = 0; i <= len; i++) {
      if (i === len || this.text.charCodeAt(i) === 10) {
        let lineEnd = i;
        if (lineEnd > start && this.text.charCodeAt(lineEnd - 1) === 13) {
          lineEnd--;
        }
        this._lineStarts.push(start);
        this._lines.push(this.text.slice(start, lineEnd));
        start = i + 1;
      }
    }
    if (this._lines.length === 0) {
      this._lineStarts.push(0);
      this._lines.push('');
    }
  }

  _applyContentChanges(changes) {
    if (!Array.isArray(changes) || changes.length === 0) {
      return;
    }
    for (const ch of changes) {
      if (!ch || typeof ch.text !== 'string') continue;
      if (ch.range && ch.range.start && ch.range.end) {
        const startOff = this.offsetAt(ch.range.start);
        const endOff = this.offsetAt(ch.range.end);
        const lo = Math.min(startOff, endOff);
        const hi = Math.max(startOff, endOff);
        this.text = this.text.slice(0, lo) + ch.text + this.text.slice(hi);
        this._rebuildLines();
      } else if (typeof ch.rangeOffset === 'number' && typeof ch.rangeLength === 'number') {
        const lo = Math.max(0, Math.min(ch.rangeOffset, this.text.length));
        const hi = Math.max(lo, Math.min(lo + ch.rangeLength, this.text.length));
        this.text = this.text.slice(0, lo) + ch.text + this.text.slice(hi);
        this._rebuildLines();
      } else {
        this.text = ch.text;
        this._rebuildLines();
      }
    }
    this.eol = this.text.indexOf('\r\n') !== -1 ? EndOfLine.CRLF : EndOfLine.LF;
    this.lineCount = this._lines.length;
  }

  _updateFromRaw(raw) {
    if (!raw || typeof raw !== 'object') return;
    if (raw.languageId !== undefined) this.languageId = raw.languageId;
    if (typeof raw.version === 'number') this.version = raw.version;
    if (raw.isDirty !== undefined) this.isDirty = Boolean(raw.isDirty);
    if (raw.isUntitled !== undefined) this.isUntitled = Boolean(raw.isUntitled);
    if (raw.isClosed !== undefined) this.isClosed = Boolean(raw.isClosed);
    if (typeof raw.text === 'string') {
      this.text = raw.text;
      this.eol = raw.eol || (this.text.indexOf('\r\n') !== -1 ? EndOfLine.CRLF : EndOfLine.LF);
      this._rebuildLines();
      this.lineCount = typeof raw.lineCount === 'number' ? raw.lineCount : this._lines.length;
    } else if (typeof raw.eol === 'number') {
      this.eol = raw.eol;
    }
  }

  validatePosition(position) {
    const line = Math.max(0, Math.min(Math.trunc((position && position.line) || 0), this._lines.length - 1));
    const maxChar = this._lines[line].length;
    const character = Math.max(0, Math.min(Math.trunc((position && position.character) || 0), maxChar));
    return new Position(line, character);
  }

  validateRange(range) {
    const start = this.validatePosition(range && range.start);
    const end = this.validatePosition(range && range.end);
    if (start.isAfter(end)) {
      return new Range(end, start);
    }
    return new Range(start, end);
  }

  offsetAt(position) {
    const p = this.validatePosition(position);
    return this._lineStarts[p.line] + p.character;
  }

  positionAt(offset) {
    const clamped = Math.max(0, Math.min(Math.trunc(offset || 0), this.text.length));
    let lo = 0;
    let hi = this._lineStarts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (this._lineStarts[mid] <= clamped) {
        lo = mid;
      } else {
        hi = mid - 1;
      }
    }
    const col = Math.min(clamped - this._lineStarts[lo], this._lines[lo].length);
    return new Position(lo, col);
  }

  getText(range) {
    if (!range || !range.start || !range.end) {
      return this.text;
    }
    const startOffset = this.offsetAt(range.start);
    const endOffset = this.offsetAt(range.end);
    const lo = Math.min(startOffset, endOffset);
    const hi = Math.max(startOffset, endOffset);
    return this.text.slice(lo, hi);
  }

  lineAt(lineOrPos) {
    const lineNum = typeof lineOrPos === 'number' ? lineOrPos : (lineOrPos && lineOrPos.line) || 0;
    const clamped = Math.max(0, Math.min(Math.trunc(lineNum), this._lines.length - 1));
    const text = this._lines[clamped] || '';
    const firstNonWs = text.search(/\S/);
    const lineStart = this._lineStarts[clamped];
    const nextStart = clamped + 1 < this._lineStarts.length ? this._lineStarts[clamped + 1] : this.text.length;
    const endInc = this.positionAt(nextStart);
    return {
      lineNumber: clamped,
      text,
      range: new Range(clamped, 0, clamped, text.length),
      rangeIncludingLineBreak: new Range(new Position(clamped, 0), endInc),
      firstNonWhitespaceCharacterIndex: firstNonWs === -1 ? text.length : firstNonWs,
      isEmptyOrWhitespace: text.trim().length === 0,
      _byteStart: lineStart,
    };
  }

  getWordRangeAtPosition(position, regex) {
    const pos = this.validatePosition(position);
    const lineText = this._lines[pos.line] || '';
    let wordRegex;
    if (regex instanceof RegExp) {
      const flags = regex.flags.indexOf('g') !== -1 ? regex.flags : regex.flags + 'g';
      wordRegex = new RegExp(regex.source, flags);
    } else {
      wordRegex = new RegExp(DEFAULT_WORD_PATTERN_SRC, 'g');
    }
    let match;
    while ((match = wordRegex.exec(lineText)) !== null) {
      const start = match.index;
      const end = start + match[0].length;
      if (match[0].length === 0) {
        wordRegex.lastIndex += 1;
        continue;
      }
      if (pos.character >= start && pos.character <= end) {
        return new Range(pos.line, start, pos.line, end);
      }
      if (start > pos.character) {
        break;
      }
    }
    return undefined;
  }

  async save() {
    const res = await rpc.call('workspace.saveTextDocument', {
      uri: this.uri.toString(),
    });
    if (res === true) {
      this.isDirty = false;
      return true;
    }
    return false;
  }
}

function getDocumentProxy(uriLike) {
  if (!uriLike) return undefined;
  const key = canonicalDocKey(uriLike);
  return _openDocuments.get(key);
}

function upsertDocumentProxy(raw) {
  if (!raw || typeof raw !== 'object' || !raw.uri) {
    return null;
  }
  const key = canonicalDocKey(raw.uri);
  let doc = _openDocuments.get(key);
  if (doc) {
    doc._updateFromRaw(raw);
  } else {
    doc = new TextDocumentProxy(raw);
    _openDocuments.set(key, doc);
  }
  return doc;
}

function computeMinimalContentChange(prevDoc, newText) {
  const oldText = prevDoc.text;
  if (oldText === newText) {
    return [];
  }
  let prefix = 0;
  const minLen = Math.min(oldText.length, newText.length);
  while (prefix < minLen && oldText.charCodeAt(prefix) === newText.charCodeAt(prefix)) {
    prefix++;
  }
  let oldEnd = oldText.length;
  let newEnd = newText.length;
  while (oldEnd > prefix && newEnd > prefix && oldText.charCodeAt(oldEnd - 1) === newText.charCodeAt(newEnd - 1)) {
    oldEnd--;
    newEnd--;
  }
  const startPos = prevDoc.positionAt(prefix);
  const endPos = prevDoc.positionAt(oldEnd);
  return [
    {
      range: new Range(startPos, endPos),
      rangeOffset: prefix,
      rangeLength: oldEnd - prefix,
      text: newText.slice(prefix, newEnd),
    },
  ];
}

function mapFsRpcError(err, uri) {
  if (!err || typeof err !== 'object') {
    return err;
  }
  const code = err.code;
  if (code === 'ENOENT') return FileSystemError.FileNotFound(uri);
  if (code === 'EEXIST') return FileSystemError.FileExists(uri);
  if (code === 'ENOTDIR') return FileSystemError.FileNotADirectory(uri);
  if (code === 'EISDIR') return FileSystemError.FileIsADirectory(uri);
  if (code === 'EACCES' || code === 'EPERM') return FileSystemError.NoPermissions(uri);
  return err;
}

const workspaceFs = {
  async stat(uri) {
    const u = uriFromInput(uri);
    const localProvider = u.scheme && u.scheme !== 'file' ? _fsProviders.get(u.scheme.toLowerCase()) : null;
    if (localProvider && typeof localProvider.provider.stat === 'function') {
      return await localProvider.provider.stat(u);
    }
    if (u.scheme && u.scheme !== 'file') {
      try {
        return await rpc.call('workspace.fs.stat', { uri: u.toString() });
      } catch (err) {
        throw mapFsRpcError(err, u);
      }
    }
    try {
      const st = await rpc.call('fs.stat', { path: u.toString() });
      if (!st) {
        return { type: FileType.Unknown, ctime: 0, mtime: 0, size: 0 };
      }
      let type = FileType.Unknown;
      if (st.isFile) type |= FileType.File;
      if (st.isDirectory) type |= FileType.Directory;
      if (st.isSymbolicLink) type |= FileType.SymbolicLink;
      return {
        type,
        ctime: 0,
        mtime: typeof st.mtimeMs === 'number' ? st.mtimeMs : 0,
        size: typeof st.size === 'number' ? st.size : 0,
      };
    } catch (err) {
      throw mapFsRpcError(err, u);
    }
  },

  async readDirectory(uri) {
    const u = uriFromInput(uri);
    const localProvider = u.scheme && u.scheme !== 'file' ? _fsProviders.get(u.scheme.toLowerCase()) : null;
    if (localProvider && typeof localProvider.provider.readDirectory === 'function') {
      return await localProvider.provider.readDirectory(u);
    }
    if (u.scheme && u.scheme !== 'file') {
      try {
        const entries = await rpc.call('workspace.fs.readDirectory', { uri: u.toString() });
        return Array.isArray(entries) ? entries : [];
      } catch (err) {
        throw mapFsRpcError(err, u);
      }
    }
    try {
      const entries = await rpc.call('fs.readdir', { path: u.toString(), withFileTypes: true });
      if (!Array.isArray(entries)) {
        return [];
      }
      return entries.map((e) => {
        if (typeof e === 'string') {
          return [e, FileType.Unknown];
        }
        let t = FileType.Unknown;
        if (e.isFile) t |= FileType.File;
        if (e.isDirectory) t |= FileType.Directory;
        if (e.isSymbolicLink) t |= FileType.SymbolicLink;
        return [e.name, t];
      });
    } catch (err) {
      throw mapFsRpcError(err, u);
    }
  },

  async createDirectory(uri) {
    const u = uriFromInput(uri);
    const localProvider = u.scheme && u.scheme !== 'file' ? _fsProviders.get(u.scheme.toLowerCase()) : null;
    if (localProvider) {
      if (localProvider.options.isReadonly) {
        throw FileSystemError.NoPermissions(u);
      }
      if (typeof localProvider.provider.createDirectory === 'function') {
        await localProvider.provider.createDirectory(u);
        return;
      }
    }
    if (u.scheme && u.scheme !== 'file') {
      try {
        await rpc.call('workspace.fs.createDirectory', { uri: u.toString() });
        return;
      } catch (err) {
        throw mapFsRpcError(err, u);
      }
    }
    try {
      await rpc.call('fs.mkdir', { path: u.toString(), options: { recursive: true } });
    } catch (err) {
      throw mapFsRpcError(err, u);
    }
  },

  async readFile(uri) {
    const u = uriFromInput(uri);
    const localProvider = u.scheme && u.scheme !== 'file' ? _fsProviders.get(u.scheme.toLowerCase()) : null;
    if (localProvider && typeof localProvider.provider.readFile === 'function') {
      return await localProvider.provider.readFile(u);
    }
    if (u.scheme && u.scheme !== 'file') {
      try {
        const bytes = await rpc.call('workspace.fs.readFile', { uri: u.toString() });
        if (bytes instanceof Uint8Array) return bytes;
        if (Array.isArray(bytes)) return Uint8Array.from(bytes);
        return Buffer.from(String(bytes ?? ''), 'utf8');
      } catch (err) {
        throw mapFsRpcError(err, u);
      }
    }
    try {
      const bytes = await rpc.call('fs.readFile', { path: u.toString(), encoding: null });
      if (bytes instanceof Uint8Array) return bytes;
      if (Array.isArray(bytes)) return Uint8Array.from(bytes);
      if (typeof bytes === 'string') return Buffer.from(bytes, 'utf8');
      return new Uint8Array(0);
    } catch (err) {
      throw mapFsRpcError(err, u);
    }
  },

  async writeFile(uri, content) {
    const u = uriFromInput(uri);
    const localProvider = u.scheme && u.scheme !== 'file' ? _fsProviders.get(u.scheme.toLowerCase()) : null;
    if (localProvider) {
      if (localProvider.options.isReadonly) {
        throw FileSystemError.NoPermissions(u);
      }
      if (typeof localProvider.provider.writeFile === 'function') {
        const bytes = content instanceof Uint8Array ? content : Buffer.from(String(content ?? ''), 'utf8');
        await localProvider.provider.writeFile(u, bytes, { create: true, overwrite: true });
        return;
      }
    }
    if (u.scheme && u.scheme !== 'file') {
      try {
        const data = content instanceof Uint8Array ? Array.from(content) : Array.from(Buffer.from(String(content ?? ''), 'utf8'));
        await rpc.call('workspace.fs.writeFile', { uri: u.toString(), content: data, options: { create: true, overwrite: true } });
        return;
      } catch (err) {
        throw mapFsRpcError(err, u);
      }
    }
    try {
      const data = content instanceof Uint8Array
        ? Array.from(content)
        : (Buffer.isBuffer(content) ? Array.from(content) : String(content ?? ''));
      await rpc.call('fs.writeFile', { path: u.toString(), data });
    } catch (err) {
      throw mapFsRpcError(err, u);
    }
  },

  async delete(uri, options = {}) {
    const u = uriFromInput(uri);
    const localProvider = u.scheme && u.scheme !== 'file' ? _fsProviders.get(u.scheme.toLowerCase()) : null;
    if (localProvider) {
      if (localProvider.options.isReadonly) {
        throw FileSystemError.NoPermissions(u);
      }
      if (typeof localProvider.provider.delete === 'function') {
        await localProvider.provider.delete(u, { recursive: Boolean(options && options.recursive) });
        return;
      }
    }
    if (u.scheme && u.scheme !== 'file') {
      try {
        await rpc.call('workspace.fs.delete', {
          uri: u.toString(),
          options: {
            recursive: Boolean(options && options.recursive),
            useTrash: Boolean(options && options.useTrash),
          },
        });
        return;
      } catch (err) {
        throw mapFsRpcError(err, u);
      }
    }
    try {
      await rpc.call('fs.rm', {
        path: u.toString(),
        options: {
          recursive: Boolean(options && options.recursive),
          force: false,
        },
      });
    } catch (err) {
      throw mapFsRpcError(err, u);
    }
  },

  async rename(source, target, options = {}) {
    const src = uriFromInput(source);
    const dst = uriFromInput(target);
    const localProvider = src.scheme && src.scheme !== 'file' ? _fsProviders.get(src.scheme.toLowerCase()) : null;
    if (localProvider && src.scheme.toLowerCase() === dst.scheme.toLowerCase()) {
      if (localProvider.options.isReadonly) {
        throw FileSystemError.NoPermissions(src);
      }
      if (typeof localProvider.provider.rename === 'function') {
        await localProvider.provider.rename(src, dst, { overwrite: Boolean(options && options.overwrite) });
        return;
      }
    }
    if ((src.scheme && src.scheme !== 'file') || (dst.scheme && dst.scheme !== 'file')) {
      try {
        await rpc.call('workspace.fs.rename', {
          source: src.toString(),
          target: dst.toString(),
          options: { overwrite: Boolean(options && options.overwrite) },
        });
        return;
      } catch (err) {
        throw mapFsRpcError(err, src);
      }
    }
    try {
      if (!(options && options.overwrite)) {
        try {
          const existing = await rpc.call('fs.stat', { path: dst.toString() });
          if (existing && !existing.error) {
            throw FileSystemError.FileExists(dst);
          }
        } catch (stErr) {
          if (stErr instanceof FileSystemError) throw stErr;
        }
      }
      await rpc.call('fs.rename', { oldPath: src.toString(), newPath: dst.toString() });
    } catch (err) {
      throw mapFsRpcError(err, src);
    }
  },

  async copy(source, target, options = {}) {
    const src = uriFromInput(source);
    const dst = uriFromInput(target);
    const srcLocal = src.scheme && src.scheme !== 'file' ? _fsProviders.get(src.scheme.toLowerCase()) : null;
    const dstLocal = dst.scheme && dst.scheme !== 'file' ? _fsProviders.get(dst.scheme.toLowerCase()) : null;
    if (srcLocal && dstLocal && src.scheme.toLowerCase() === dst.scheme.toLowerCase()) {
      if (dstLocal.options.isReadonly) {
        throw FileSystemError.NoPermissions(dst);
      }
      if (typeof srcLocal.provider.copy === 'function') {
        await srcLocal.provider.copy(src, dst, { overwrite: Boolean(options && options.overwrite) });
        return;
      }
      // Fallback: readFile + writeFile on same local custom provider
      const bytes = await workspaceFs.readFile(src);
      await workspaceFs.writeFile(dst, bytes);
      return;
    }
    if ((src.scheme && src.scheme !== 'file') || (dst.scheme && dst.scheme !== 'file')) {
      try {
        await rpc.call('workspace.fs.copy', {
          source: src.toString(),
          target: dst.toString(),
          options: { overwrite: Boolean(options && options.overwrite) },
        });
        return;
      } catch (err) {
        throw mapFsRpcError(err, src);
      }
    }
    try {
      const mode = options && options.overwrite ? 0 : 1;
      await rpc.call('fs.copyFile', { src: src.toString(), dest: dst.toString(), mode });
    } catch (err) {
      throw mapFsRpcError(err, src);
    }
  },

  isWritableFileSystem(scheme) {
    if (scheme === 'file') return true;
    const entry = scheme ? _fsProviders.get(String(scheme).toLowerCase()) : null;
    if (!entry) return undefined;
    return !entry.options.isReadonly;
  },
};

const workspace = {
  get rootPath() {
    return _workspaceFolders.length > 0 ? _workspaceFolders[0].uri.fsPath : null;
  },

  get workspaceFolders() {
    return _workspaceFolders.slice();
  },

  get workspaceFile() {
    return _workspaceFile;
  },

  get isTrusted() {
    return _isWorkspaceTrusted;
  },

  get name() {
    return _workspaceFolders.length > 0 ? _workspaceFolders[0].name : undefined;
  },

  get textDocuments() {
    return Array.from(_openDocuments.values());
  },

  get notebookDocuments() {
    return Array.from(_openNotebooks.values());
  },

  fs: workspaceFs,

  getWorkspaceFolder(uri) {
    if (!uri || _workspaceFolders.length === 0) {
      return undefined;
    }
    const u = uriFromInput(uri);
    const targetNorm = normalizePathForCompare(u.fsPath || u.path);
    if (!targetNorm) {
      return undefined;
    }
    let best = undefined;
    let bestLen = -1;
    for (const folder of _workspaceFolders) {
      const folderNorm = normalizePathForCompare(folder.uri.fsPath || folder.uri.path);
      if (pathStartsWithNormalized(targetNorm, folderNorm) && folderNorm.length > bestLen) {
        best = folder;
        bestLen = folderNorm.length;
      }
    }
    return best;
  },

  updateWorkspaceFolders(start, deleteCount, ...workspaceFoldersToAdd) {
    if (typeof start !== 'number' || start < 0 || start > _workspaceFolders.length) {
      return false;
    }
    const delCount = typeof deleteCount === 'number' && deleteCount > 0 ? deleteCount : 0;
    const additions = workspaceFoldersToAdd
      .filter((f) => f && f.uri)
      .map((f, idx) => normalizeWorkspaceFolder({ uri: f.uri, name: f.name, index: start + idx }, start + idx));

    const next = _workspaceFolders.slice();
    const removed = next.splice(start, delCount, ...additions);
    for (let i = 0; i < next.length; i++) {
      next[i] = { ...next[i], index: i };
    }
    _workspaceFolders = next;
    rpc.fireAndForget('workspace.updateWorkspaceFolders', {
      start,
      deleteCount: delCount,
      foldersToAdd: additions.map((f) => ({ uri: f.uri.toString(), name: f.name })),
    });
    if (additions.length > 0 || removed.length > 0) {
      _onDidChangeWorkspaceFolders.fire({ added: additions, removed });
    }
    return true;
  },

  asRelativePath(pathOrUri, includeWorkspaceFolder) {
    const rawStr = typeof pathOrUri === 'string'
      ? pathOrUri
      : (pathOrUri && (pathOrUri.fsPath || pathOrUri.path)) || '';
    const u = typeof pathOrUri === 'string'
      ? (hasUriScheme(pathOrUri) ? Uri.parse(pathOrUri) : Uri.file(pathOrUri))
      : uriFromInput(pathOrUri);
    const folder = this.getWorkspaceFolder(u);
    if (!folder) {
      return rawStr.split('\\').join('/');
    }
    const targetNorm = (u.fsPath || u.path).split('\\').join('/');
    const folderFs = (folder.uri.fsPath || folder.uri.path).split('\\').join('/').replace(/\/+$/, '');
    let rel = targetNorm.slice(folderFs.length).replace(/^\/+/, '');
    const shouldPrepend = includeWorkspaceFolder === true ||
      (includeWorkspaceFolder === undefined && _workspaceFolders.length > 1);
    if (shouldPrepend && folder.name) {
      rel = rel ? `${folder.name}/${rel}` : folder.name;
    }
    return rel;
  },

  getConfiguration(section, scope) {
    const syncData = rpc.hasSyncTransport()
      ? rpc.callSync('workspace.getConfiguration', { section, scope })
      : null;
    const data = syncData !== null && syncData !== undefined
      ? syncData
      : getMergedConfigFromCache(section, scope);
    return new WorkspaceConfiguration(section, data || {}, scope);
  },

  createFileSystemWatcher(globPattern, ignoreCreateEvents = false, ignoreChangeEvents = false, ignoreDeleteEvents = false) {
    const id = `fsw_${nextWatcherId++}`;
    const onDidCreateEmitter = new EventEmitter();
    const onDidChangeEmitter = new EventEmitter();
    const onDidDeleteEmitter = new EventEmitter();
    const serializedPattern = globPattern && typeof globPattern.toJSON === 'function'
      ? globPattern.toJSON()
      : String(globPattern ?? '**/*');
    let disposed = false;

    const watcher = {
      _id: id,
      ignoreCreateEvents: Boolean(ignoreCreateEvents),
      ignoreChangeEvents: Boolean(ignoreChangeEvents),
      ignoreDeleteEvents: Boolean(ignoreDeleteEvents),
      onDidCreate: onDidCreateEmitter.event,
      onDidChange: onDidChangeEmitter.event,
      onDidDelete: onDidDeleteEmitter.event,
      _dispatchEvent(type, uriLike) {
        if (disposed || !uriLike) return;
        const uri = uriFromInput(uriLike);
        if ((type === 'create' || type === 'created' || type === 2) && !this.ignoreCreateEvents) {
          onDidCreateEmitter.fire(uri);
        } else if ((type === 'change' || type === 'changed' || type === 1) && !this.ignoreChangeEvents) {
          onDidChangeEmitter.fire(uri);
        } else if ((type === 'delete' || type === 'deleted' || type === 3) && !this.ignoreDeleteEvents) {
          onDidDeleteEmitter.fire(uri);
        }
      },
      dispose() {
        if (disposed) return;
        disposed = true;
        _fileSystemWatchers.delete(id);
        onDidCreateEmitter.dispose();
        onDidChangeEmitter.dispose();
        onDidDeleteEmitter.dispose();
        rpc.fireAndForget('workspace.disposeFileSystemWatcher', { id });
      },
    };

    _fileSystemWatchers.set(id, watcher);
    rpc.fireAndForget('workspace.createFileSystemWatcher', {
      id,
      globPattern: serializedPattern,
      ignoreCreateEvents: watcher.ignoreCreateEvents,
      ignoreChangeEvents: watcher.ignoreChangeEvents,
      ignoreDeleteEvents: watcher.ignoreDeleteEvents,
    });
    return watcher;
  },

  async openTextDocument(uriOrFileName) {
    let payload;
    if (uriOrFileName === undefined || uriOrFileName === null) {
      payload = {};
    } else if (typeof uriOrFileName === 'string') {
      const uri = hasUriScheme(uriOrFileName) ? Uri.parse(uriOrFileName) : Uri.file(uriOrFileName);
      payload = { uri: uri.toString() };
    } else if (uriOrFileName && typeof uriOrFileName === 'object' && !(uriOrFileName instanceof Uri) && ('language' in uriOrFileName || 'content' in uriOrFileName) && !('uri' in uriOrFileName) && !('scheme' in uriOrFileName)) {
      payload = {
        language: uriOrFileName.language,
        content: uriOrFileName.content,
      };
    } else if (uriOrFileName && typeof uriOrFileName.toString === 'function') {
      payload = { uri: uriOrFileName.toString() };
    } else {
      payload = { uri: String(uriOrFileName || '') };
    }

    const res = await rpc.call('workspace.openTextDocument', payload);
    if (res && typeof res === 'object') {
      return upsertDocumentProxy(res);
    }
    return res;
  },

  async openNotebookDocument(uriOrNotebookType, content) {
    let payload;
    if (typeof uriOrNotebookType === 'string' && !hasUriScheme(uriOrNotebookType) && content !== undefined) {
      payload = { notebookType: uriOrNotebookType, content };
    } else {
      payload = { uri: uriFromInput(uriOrNotebookType).toString() };
    }
    const res = await rpc.call('workspace.openNotebookDocument', payload);
    if (res && typeof res === 'object') {
      const uri = res.uri ? uriFromInput(res.uri) : Uri.parse(`untitled:notebook-${Date.now()}`);
      const doc = {
        ...res,
        uri,
        cellCount: Array.isArray(res.cells) ? res.cells.length : (res.cellCount || 0),
        getCells(range) {
          const cells = Array.isArray(res.cells) ? res.cells : [];
          if (!range) return cells.slice();
          return cells.slice(range.start || 0, range.end);
        },
        cellAt(idx) {
          return Array.isArray(res.cells) ? res.cells[idx] : undefined;
        },
      };
      _openNotebooks.set(uri.toString(), doc);
      return doc;
    }
    return res;
  },

  async save(uri) {
    const u = uriFromInput(uri);
    const res = await rpc.call('workspace.save', { uri: u.toString() });
    if (typeof res === 'string' && res) {
      return uriFromInput(res);
    }
    if (res === true) {
      return u;
    }
    return undefined;
  },

  async saveAs(uri) {
    const u = uriFromInput(uri);
    const res = await rpc.call('workspace.saveAs', { uri: u.toString() });
    if (typeof res === 'string' && res) {
      return uriFromInput(res);
    }
    return undefined;
  },

  async saveAll(includeUntitled = false) {
    const res = await rpc.call('workspace.saveAll', { includeUntitled: Boolean(includeUntitled) });
    return res === null ? false : Boolean(res);
  },

  async applyEdit(edit) {
    if (!edit) {
      return false;
    }
    const payload = typeof edit.toJSON === 'function' ? edit.toJSON() : edit;
    const res = await rpc.call('workspace.applyEdit', { edit: payload });
    return res === null ? false : Boolean(res);
  },

  async findFiles(include, exclude, maxResults, token) {
    if (token && token.isCancellationRequested) {
      return [];
    }
    const includePayload = include && typeof include.toJSON === 'function'
      ? include.toJSON()
      : include;
    const excludePayload = exclude === undefined
      ? undefined
      : (exclude && typeof exclude.toJSON === 'function' ? exclude.toJSON() : exclude);
    const params = { include: includePayload };
    if (excludePayload !== undefined) {
      params.exclude = excludePayload;
    }
    if (typeof maxResults === 'number') {
      params.maxResults = maxResults;
    }
    const res = await rpc.call('workspace.findFiles', params);
    if (token && token.isCancellationRequested) {
      return [];
    }
    if (!Array.isArray(res)) {
      return [];
    }
    return res.map((u) => Uri.parse(u));
  },

  registerFileSystemProvider(scheme, provider, options = {}) {
    if (typeof scheme !== 'string' || !scheme.trim()) {
      throw new Error('registerFileSystemProvider requires a non-empty scheme');
    }
    if (!provider || typeof provider !== 'object') {
      throw new Error('registerFileSystemProvider requires a provider object');
    }
    const normScheme = scheme.trim().toLowerCase();
    const normOpts = {
      isCaseSensitive: options.isCaseSensitive !== false,
      isReadonly: Boolean(options.isReadonly),
    };
    _fsProviders.set(normScheme, { provider, options: normOpts });
    let changeSub = null;
    if (typeof provider.onDidChangeFile === 'function') {
      changeSub = provider.onDidChangeFile((changes) => {
        const serialized = Array.isArray(changes)
          ? changes.map((c) => ({
            type: c.type || 1,
            uri: c.uri ? c.uri.toString() : '',
          }))
          : [];
        rpc.fireAndForget('workspace.onDidChangeFileSystem', {
          scheme: normScheme,
          changes: serialized,
        });
      });
    }
    rpc.fireAndForget('workspace.registerFileSystemProvider', {
      scheme: normScheme,
      options: normOpts,
    });
    return new Disposable(() => {
      if (changeSub && typeof changeSub.dispose === 'function') {
        changeSub.dispose();
      }
      _fsProviders.delete(normScheme);
      rpc.fireAndForget('workspace.unregisterFileSystemProvider', { scheme: normScheme });
    });
  },

  registerTextDocumentContentProvider(scheme, provider) {
    if (typeof scheme !== 'string' || !scheme.trim()) {
      throw new Error('registerTextDocumentContentProvider requires a non-empty scheme');
    }
    if (!provider || typeof provider.provideTextDocumentContent !== 'function') {
      throw new Error('registerTextDocumentContentProvider requires provideTextDocumentContent()');
    }
    const normScheme = scheme.trim().toLowerCase();
    _contentProviders.set(normScheme, provider);
    let changeSub = null;
    if (typeof provider.onDidChange === 'function') {
      changeSub = provider.onDidChange((uri) => {
        rpc.fireAndForget('workspace.onDidChangeTextDocumentContent', {
          uri: uri ? uri.toString() : `${normScheme}://`,
        });
      });
    }
    rpc.fireAndForget('workspace.registerTextDocumentContentProvider', { scheme: normScheme });
    return new Disposable(() => {
      if (changeSub && typeof changeSub.dispose === 'function') {
        changeSub.dispose();
      }
      _contentProviders.delete(normScheme);
      rpc.fireAndForget('workspace.unregisterTextDocumentContentProvider', { scheme: normScheme });
    });
  },

  registerNotebookSerializer(notebookType, serializer, options) {
    return require('./notebooks').notebooks.registerNotebookSerializer(
      notebookType,
      serializer,
      options
    );
  },

  // Events
  onDidChangeWorkspaceFolders: _onDidChangeWorkspaceFolders.event,
  onDidGrantWorkspaceTrust: _onDidGrantWorkspaceTrust.event,
  onDidChangeConfiguration: _onDidChangeConfiguration.event,
  onDidOpenTextDocument: _onDidOpenTextDocument.event,
  onDidCloseTextDocument: _onDidCloseTextDocument.event,
  onDidChangeTextDocument: _onDidChangeTextDocument.event,
  onWillSaveTextDocument: makeWillEvent(_willSaveListeners),
  onDidSaveTextDocument: _onDidSaveTextDocument.event,
  onWillCreateFiles: makeWillEvent(_willCreateListeners),
  onDidCreateFiles: _onDidCreateFiles.event,
  onWillDeleteFiles: makeWillEvent(_willDeleteListeners),
  onDidDeleteFiles: _onDidDeleteFiles.event,
  onWillRenameFiles: makeWillEvent(_willRenameListeners),
  onDidRenameFiles: _onDidRenameFiles.event,
  onDidOpenNotebookDocument: _onDidOpenNotebookDocument.event,
  onDidCloseNotebookDocument: _onDidCloseNotebookDocument.event,
  onDidChangeNotebookDocument: _onDidChangeNotebookDocument.event,
  onDidSaveNotebookDocument: _onDidSaveNotebookDocument.event,
};

Object.defineProperty(workspace, '_TextDocumentProxy', {
  value: TextDocumentProxy,
  enumerable: false,
});
Object.defineProperty(workspace, '_uriFromInput', {
  value: uriFromInput,
  enumerable: false,
});
Object.defineProperty(workspace, '_upsertDocumentProxy', {
  value: upsertDocumentProxy,
  enumerable: false,
});
Object.defineProperty(workspace, '_getDocumentProxy', {
  value: getDocumentProxy,
  enumerable: false,
});
Object.defineProperty(workspace, '_dispatchWillSaveTextDocument', {
  value: async function _dispatchWillSaveTextDocument(params) {
    const rawDoc = params && (params.document || (params.uri ? { uri: params.uri } : null));
    const doc = rawDoc
      ? (getDocumentProxy(rawDoc.uri) || upsertDocumentProxy(rawDoc))
      : new TextDocumentProxy({ uri: 'untitled:Untitled-1' });
    const reason = (params && typeof params.reason === 'number') ? params.reason : TextDocumentSaveReason.Manual;
    const timeoutMs = (params && typeof params.timeoutMs === 'number' && params.timeoutMs > 0) ? params.timeoutMs : 1500;
    const waitPromises = [];
    const ev = {
      document: doc,
      reason,
      waitUntil(thenable) {
        if (thenable !== undefined && thenable !== null) {
          waitPromises.push(Promise.resolve(thenable));
        }
      },
    };
    for (const listener of Array.from(_willSaveListeners)) {
      try {
        listener(ev);
      } catch (err) {
        console.error('[RustCode ExtHost] Error in onWillSaveTextDocument listener:', err);
      }
    }
    if (waitPromises.length === 0) {
      return { edits: [] };
    }
    let timer = null;
    const timeoutPromise = new Promise((resolve) => {
      timer = setTimeout(() => resolve('__timeout__'), timeoutMs);
    });
    const settled = await Promise.race([Promise.allSettled(waitPromises), timeoutPromise]);
    if (timer) clearTimeout(timer);
    const edits = [];
    if (Array.isArray(settled)) {
      for (const item of settled) {
        if (item.status === 'fulfilled' && Array.isArray(item.value)) {
          for (const edit of item.value) {
            if (edit && typeof edit === 'object') {
              edits.push(edit);
            }
          }
        }
      }
    }
    return { edits };
  },
  enumerable: false,
});
Object.defineProperty(workspace, '_dispatchWillFileOp', {
  value: async function _dispatchWillFileOp(method, params) {
    let listenerSet = null;
    let filesPayload = [];
    if (method === 'workspace.willCreateFiles') {
      listenerSet = _willCreateListeners;
      filesPayload = Array.isArray(params.files) ? params.files.map(uriFromInput) : [];
    } else if (method === 'workspace.willDeleteFiles') {
      listenerSet = _willDeleteListeners;
      filesPayload = Array.isArray(params.files) ? params.files.map(uriFromInput) : [];
    } else if (method === 'workspace.willRenameFiles') {
      listenerSet = _willRenameListeners;
      filesPayload = Array.isArray(params.files)
        ? params.files.map((f) => ({
            oldUri: uriFromInput(f.oldUri),
            newUri: uriFromInput(f.newUri),
          }))
        : [];
    }
    if (!listenerSet || listenerSet.size === 0) {
      return { edits: [] };
    }
    const { token, cleanup } = rpc.createCancellationToken(params);
    const waitPromises = [];
    const ev = {
      token,
      files: filesPayload,
      waitUntil(thenable) {
        if (thenable !== undefined && thenable !== null) {
          waitPromises.push(Promise.resolve(thenable));
        }
      },
    };
    try {
      for (const listener of Array.from(listenerSet)) {
        try {
          listener(ev);
        } catch (err) {
          console.error(`[RustCode ExtHost] Error in ${method} listener:`, err);
        }
      }
      if (waitPromises.length === 0) {
        return { edits: [] };
      }
      const timeoutMs = (params && typeof params.timeoutMs === 'number' && params.timeoutMs > 0) ? params.timeoutMs : 1500;
      let timer = null;
      const timeoutPromise = new Promise((resolve) => {
        timer = setTimeout(() => resolve('__timeout__'), timeoutMs);
        if (timer && typeof timer.unref === 'function') timer.unref();
      });
      const settled = await Promise.race([Promise.allSettled(waitPromises), timeoutPromise]);
      if (timer) clearTimeout(timer);
      const edits = [];
      if (Array.isArray(settled)) {
        for (const item of settled) {
          if (item.status === 'fulfilled' && item.value && typeof item.value === 'object') {
            edits.push(typeof item.value.toJSON === 'function' ? item.value.toJSON() : item.value);
          }
        }
      }
      return { edits };
    } finally {
      cleanup();
    }
  },
  enumerable: false,
});
Object.defineProperty(workspace, '_registerExtensionConfigDefaults', {
  value: registerExtensionConfigDefaults,
  enumerable: false,
});
Object.defineProperty(workspace, '_dispatchVfsRequest', {
  value: async function _dispatchVfsRequest(method, params) {
    const rawUri = params && params.uri ? String(params.uri) : '';
    const uri = Uri.parse(rawUri);
    const scheme = (uri.scheme || '').toLowerCase();
    if (method === 'vfs.provideTextDocumentContent') {
      const provider = _contentProviders.get(scheme);
      if (!provider) {
        throw new Error(`TextDocumentContentProvider not registered for scheme '${scheme}'`);
      }
      const { token, cleanup } = rpc.createCancellationToken(params);
      try {
        const content = await provider.provideTextDocumentContent(uri, token);
        return content === undefined || content === null ? '' : String(content);
      } finally {
        cleanup();
      }
    }
    const entry = _fsProviders.get(scheme);
    if (!entry || !entry.provider) {
      throw new Error(`FileSystemProvider not registered for scheme '${scheme}'`);
    }
    const p = entry.provider;
    switch (method) {
      case 'vfs.stat':
        return await p.stat(uri);
      case 'vfs.readDirectory':
        return await p.readDirectory(uri);
      case 'vfs.readFile': {
        const bytes = await p.readFile(uri);
        return bytes instanceof Uint8Array ? Array.from(bytes) : Array.from(Buffer.from(String(bytes ?? ''), 'utf8'));
      }
      case 'vfs.writeFile': {
        if (entry.options.isReadonly) {
          throw FileSystemError.NoPermissions(uri);
        }
        const rawBytes = Array.isArray(params.content) ? Uint8Array.from(params.content) : Buffer.from(String(params.content ?? ''), 'utf8');
        await p.writeFile(uri, rawBytes, params.options || { create: true, overwrite: true });
        return { written: true };
      }
      case 'vfs.delete':
        if (entry.options.isReadonly) throw FileSystemError.NoPermissions(uri);
        await p.delete(uri, params.options || { recursive: false });
        return { deleted: true };
      case 'vfs.createDirectory':
        if (entry.options.isReadonly) throw FileSystemError.NoPermissions(uri);
        await p.createDirectory(uri);
        return { created: true };
      case 'vfs.rename':
        if (entry.options.isReadonly) throw FileSystemError.NoPermissions(uri);
        await p.rename(uri, Uri.parse(params.newUri || params.target || ''), params.options || { overwrite: false });
        return { renamed: true };
      case 'vfs.copy':
        if (entry.options.isReadonly) throw FileSystemError.NoPermissions(uri);
        if (typeof p.copy === 'function') {
          await p.copy(uri, Uri.parse(params.newUri || params.target || ''), params.options || { overwrite: false });
        } else {
          const bytes = await p.readFile(uri);
          await p.writeFile(Uri.parse(params.newUri || params.target || ''), bytes, { create: true, overwrite: Boolean(params.options && params.options.overwrite) });
        }
        return { copied: true };
      default:
        throw new Error(`Unknown VFS method '${method}'`);
    }
  },
  enumerable: false,
});

// Wire raw RPC notifications -> cache updates + VS Code proxy events
rpc.createEvent('workspace.onDidChangeWorkspaceFolders')((payload) => {
  const list = Array.isArray(payload) ? payload : (payload && payload.folders);
  if (!Array.isArray(list)) {
    return;
  }
  const diff = applyWorkspaceFoldersList(list);
  if (diff.added.length > 0 || diff.removed.length > 0) {
    _onDidChangeWorkspaceFolders.fire(diff);
  }
});

rpc.createEvent('workspace.onDidChangeWorkspaceFile')((payload) => {
  const raw = typeof payload === 'string' ? payload : (payload && payload.uri);
  _workspaceFile = raw ? uriFromInput(raw) : undefined;
});

rpc.createEvent('workspace.onDidChangeTrust')((payload) => {
  const next = payload && typeof payload === 'object' && typeof payload.isTrusted === 'boolean'
    ? payload.isTrusted
    : Boolean(payload);
  const prev = _isWorkspaceTrusted;
  _isWorkspaceTrusted = next;
  if (!prev && next) {
    _onDidGrantWorkspaceTrust.fire();
  }
});

rpc.createEvent('workspace.onDidGrantWorkspaceTrust')((payload) => {
  const next = payload && typeof payload === 'object' && typeof payload.isTrusted === 'boolean'
    ? payload.isTrusted
    : true;
  const prev = _isWorkspaceTrusted;
  _isWorkspaceTrusted = next;
  if (!prev && next) {
    _onDidGrantWorkspaceTrust.fire();
  }
});

rpc.createEvent('workspace.onDidChangeConfiguration')((payload) => {
  const affectedKeys = payload && Array.isArray(payload.affectedKeys)
    ? payload.affectedKeys
    : ['*'];
  const rawAffectedFolders = payload && Array.isArray(payload.affectedFolderUris)
    ? payload.affectedFolderUris
    : (payload && payload.scope ? [payload.scope] : []);
  const affectedFolderNorms = rawAffectedFolders
    .map((u) => normalizePathForCompare(uriFromInput(u).fsPath))
    .filter(Boolean);
  if (payload && payload.config && typeof payload.config === 'object') {
    _configCache.root = expandDottedConfigObject(payload.config);
  }
  if (payload && payload.defaults && typeof payload.defaults === 'object') {
    _configCache.defaults = expandDottedConfigObject(payload.defaults);
  }
  if (payload && payload.globalConfig && typeof payload.globalConfig === 'object') {
    _configCache.global = expandDottedConfigObject(payload.globalConfig);
  }
  if (payload && payload.workspaceConfig && typeof payload.workspaceConfig === 'object') {
    _configCache.workspace = expandDottedConfigObject(payload.workspaceConfig);
  }
  if (payload && payload.folderConfigs && typeof payload.folderConfigs === 'object') {
    _configCache.folders.clear();
    for (const [uriStr, cfgVal] of Object.entries(payload.folderConfigs)) {
      const fsPath = uriFromInput(uriStr).fsPath;
      _configCache.folders.set(normalizePathForCompare(fsPath), expandDottedConfigObject(cfgVal));
    }
  }
  const ev = {
    affectsConfiguration(section, scope) {
      if (typeof section !== 'string' || !section) {
        return false;
      }
      let keyMatches = false;
      if (affectedKeys.includes('*')) {
        keyMatches = true;
      } else {
        for (const k of affectedKeys) {
          if (k === section || k.startsWith(section + '.') || section.startsWith(k + '.')) {
            keyMatches = true;
            break;
          }
        }
      }
      if (!keyMatches) {
        return false;
      }
      if (scope !== undefined && scope !== null && affectedFolderNorms.length > 0) {
        let scopeUriLike = null;
        if (scope instanceof Uri || typeof scope === 'string') {
          scopeUriLike = scope;
        } else if (typeof scope === 'object') {
          if (scope.uri !== undefined && scope.uri !== null) {
            scopeUriLike = scope.uri;
          } else if (typeof scope.scheme === 'string' && typeof scope.path === 'string') {
            scopeUriLike = scope;
          }
        }
        if (scopeUriLike !== null) {
          const scopeUri = uriFromInput(scopeUriLike);
          if (scopeUri.scheme !== 'file') {
            return false;
          }
          const scopeNorm = normalizePathForCompare(scopeUri.fsPath);
          if (!scopeNorm) {
            return false;
          }
          return affectedFolderNorms.some((folderNorm) =>
            pathStartsWithNormalized(scopeNorm, folderNorm)
          );
        }
      }
      return true;
    },
  };
  _onDidChangeConfiguration.fire(ev);
});

rpc.createEvent('workspace.onDidOpenTextDocument')((payload) => {
  const doc = upsertDocumentProxy(payload);
  if (doc) {
    _onDidOpenTextDocument.fire(doc);
  }
});

rpc.createEvent('workspace.onDidChangeTextDocument')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const rawDoc = payload.document || payload;
  const key = rawDoc && rawDoc.uri ? canonicalDocKey(rawDoc.uri) : null;
  const existing = key ? _openDocuments.get(key) : null;

  const rawChanges = Array.isArray(payload.contentChanges) ? payload.contentChanges : [];
  let revivedChanges = rawChanges.map((ch) => {
    const range = ch && ch.range && ch.range.start && ch.range.end
      ? new Range(
          new Position(ch.range.start.line || 0, ch.range.start.character || 0),
          new Position(ch.range.end.line || 0, ch.range.end.character || 0)
        )
      : undefined;
    return {
      range,
      rangeOffset: typeof ch.rangeOffset === 'number' ? ch.rangeOffset : (range && existing ? existing.offsetAt(range.start) : 0),
      rangeLength: typeof ch.rangeLength === 'number' ? ch.rangeLength : (range && existing ? Math.max(0, existing.offsetAt(range.end) - existing.offsetAt(range.start)) : 0),
      text: typeof ch.text === 'string' ? ch.text : '',
    };
  });

  let doc;
  if (existing && typeof rawDoc.text !== 'string' && revivedChanges.length > 0) {
    // True incremental update: apply contentChanges directly to cached TextDocumentProxy
    existing._applyContentChanges(revivedChanges);
    if (typeof rawDoc.version === 'number') existing.version = rawDoc.version;
    if (rawDoc.isDirty !== undefined) existing.isDirty = Boolean(rawDoc.isDirty);
    if (rawDoc.languageId !== undefined) existing.languageId = rawDoc.languageId;
    doc = existing;
  } else {
    if (existing && typeof rawDoc.text === 'string' && revivedChanges.length === 0 && existing.text !== rawDoc.text) {
      // Host sent full text without contentChanges: synthesize minimal incremental diff!
      revivedChanges = computeMinimalContentChange(existing, rawDoc.text);
    }
    doc = upsertDocumentProxy(rawDoc);
  }

  if (doc) {
    _onDidChangeTextDocument.fire({
      document: doc,
      contentChanges: revivedChanges,
      reason: payload.reason === null ? undefined : payload.reason,
    });
  }
});

rpc.createEvent('workspace.onDidSaveTextDocument')((payload) => {
  const doc = upsertDocumentProxy(payload);
  if (doc) {
    doc.isDirty = false;
    _onDidSaveTextDocument.fire(doc);
  }
});

rpc.createEvent('workspace.onDidCloseTextDocument')((payload) => {
  if (!payload || typeof payload !== 'object' || !payload.uri) return;
  const key = canonicalDocKey(payload.uri);
  const existing = _openDocuments.get(key);
  let doc;
  if (existing) {
    existing._updateFromRaw({ ...payload, isClosed: true });
    _openDocuments.delete(key);
    doc = existing;
  } else {
    doc = new TextDocumentProxy({ ...payload, isClosed: true });
  }
  _onDidCloseTextDocument.fire(doc);
});

rpc.createEvent('workspace.fileSystemWatcherEvent')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const watcher = payload.id ? _fileSystemWatchers.get(payload.id) : null;
  if (watcher) {
    if (Array.isArray(payload.events)) {
      for (const ev of payload.events) {
        if (ev) watcher._dispatchEvent(ev.type, ev.uri);
      }
    } else if (payload.type && payload.uri) {
      watcher._dispatchEvent(payload.type, payload.uri);
    }
  } else if (!payload.id && payload.type && payload.uri) {
    for (const w of _fileSystemWatchers.values()) {
      w._dispatchEvent(payload.type, payload.uri);
    }
  }
});

rpc.createEvent('workspace.onDidCreateFiles')((payload) => {
  const rawFiles = Array.isArray(payload) ? payload : (payload && Array.isArray(payload.files) ? payload.files : []);
  _onDidCreateFiles.fire({ files: rawFiles.map(uriFromInput) });
});

rpc.createEvent('workspace.onDidDeleteFiles')((payload) => {
  const rawFiles = Array.isArray(payload) ? payload : (payload && Array.isArray(payload.files) ? payload.files : []);
  _onDidDeleteFiles.fire({ files: rawFiles.map(uriFromInput) });
});

rpc.createEvent('workspace.onDidRenameFiles')((payload) => {
  const rawFiles = Array.isArray(payload) ? payload : (payload && Array.isArray(payload.files) ? payload.files : []);
  _onDidRenameFiles.fire({
    files: rawFiles.map((f) => ({
      oldUri: uriFromInput(f.oldUri),
      newUri: uriFromInput(f.newUri),
    })),
  });
});

rpc.createEvent('notebooks.onDidOpenNotebookDocument')((payload) => {
  if (payload && typeof payload === 'object' && payload.uri) {
    const uri = uriFromInput(payload.uri);
    const doc = { ...payload, uri };
    _openNotebooks.set(uri.toString(), doc);
    _onDidOpenNotebookDocument.fire(doc);
  } else {
    _onDidOpenNotebookDocument.fire(payload);
  }
});

rpc.createEvent('notebooks.onDidCloseNotebookDocument')((payload) => {
  if (payload && typeof payload === 'object' && payload.uri) {
    const uri = uriFromInput(payload.uri);
    const existing = _openNotebooks.get(uri.toString());
    _openNotebooks.delete(uri.toString());
    _onDidCloseNotebookDocument.fire(existing || { ...payload, uri });
  } else {
    _onDidCloseNotebookDocument.fire(payload);
  }
});

rpc.createEvent('notebooks.onDidChangeNotebookDocument')((payload) => {
  _onDidChangeNotebookDocument.fire(payload);
});

rpc.createEvent('notebooks.onDidSaveNotebookDocument')((payload) => {
  _onDidSaveNotebookDocument.fire(payload);
});

if (rpc.hasSyncTransport()) {
  const initialFolders = rpc.callSync('workspace.getWorkspaceFolders');
  if (Array.isArray(initialFolders)) {
    applyWorkspaceFoldersList(initialFolders);
  }
  const initialCfg = rpc.callSync('workspace.getConfiguration', {});
  if (initialCfg && typeof initialCfg === 'object') {
    _configCache.root = initialCfg;
  }
  const initialDocs = rpc.callSync('workspace.getTextDocuments');
  if (Array.isArray(initialDocs)) {
    for (const d of initialDocs) {
      upsertDocumentProxy(d);
    }
  }
  const initialTrusted = rpc.callSync('workspace.isTrusted');
  if (typeof initialTrusted === 'boolean') {
    _isWorkspaceTrusted = initialTrusted;
  }
}

if (typeof rpc.registerInitHook === 'function') {
  rpc.registerInitHook(async () => {
    try {
      const trusted = await rpc.call('workspace.isTrusted');
      if (typeof trusted === 'boolean') {
        _isWorkspaceTrusted = trusted;
      }
    } catch (_) {}
    try {
      const folders = await rpc.call('workspace.getWorkspaceFolders');
      if (Array.isArray(folders) && _workspaceFolders.length === 0) {
        applyWorkspaceFoldersList(folders);
      }
    } catch (_) {}
    try {
      const wsFile = await rpc.call('workspace.getWorkspaceFile');
      if (typeof wsFile === 'string' && wsFile) {
        _workspaceFile = uriFromInput(wsFile);
      }
    } catch (_) {}
    try {
      const snap = await rpc.call('workspace.getConfigurationSnapshot', {});
      if (snap && typeof snap === 'object') {
        if (snap.config && typeof snap.config === 'object') _configCache.root = expandDottedConfigObject(snap.config);
        if (snap.defaults && typeof snap.defaults === 'object') _configCache.defaults = expandDottedConfigObject(snap.defaults);
        if (snap.globalConfig && typeof snap.globalConfig === 'object') _configCache.global = expandDottedConfigObject(snap.globalConfig);
        if (snap.workspaceConfig && typeof snap.workspaceConfig === 'object') _configCache.workspace = expandDottedConfigObject(snap.workspaceConfig);
        if (snap.folderConfigs && typeof snap.folderConfigs === 'object') {
          _configCache.folders.clear();
          for (const [uriStr, cfgVal] of Object.entries(snap.folderConfigs)) {
            _configCache.folders.set(normalizePathForCompare(uriFromInput(uriStr).fsPath), expandDottedConfigObject(cfgVal));
          }
        }
      } else {
        const cfg = await rpc.call('workspace.getConfiguration', {});
        if (cfg && typeof cfg === 'object') {
          _configCache.root = expandDottedConfigObject(cfg);
        }
      }
    } catch (_) {
      try {
        const cfg = await rpc.call('workspace.getConfiguration', {});
        if (cfg && typeof cfg === 'object') {
          _configCache.root = cfg;
        }
      } catch (_err) {}
    }
    try {
      const docs = await rpc.call('workspace.getTextDocuments');
      if (Array.isArray(docs)) {
        for (const d of docs) {
          upsertDocumentProxy(d);
        }
      }
    } catch (_) {}
  });
}

module.exports = workspace;
