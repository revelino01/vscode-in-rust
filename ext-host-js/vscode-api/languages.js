// vscode.languages API implementation

const rpc = require('../rpc-bridge');
const {
  Uri,
  Disposable,
  EventEmitter,
  RelativePattern,
  LanguageStatusSeverity,
  Diagnostic,
  Range,
  Position,
} = require('./types');

let nextProviderId = 1;
let nextLanguageStatusId = 1;

const _diagnosticCollections = new Set();
const _hostDiagnostics = new Map(); // uriStr -> Diagnostic[]
const _onDidChangeDiagnostics = new EventEmitter();

function toUriObject(uriLike) {
  if (uriLike instanceof Uri) return uriLike;
  if (typeof uriLike === 'string') {
    return uriLike.indexOf('://') !== -1 ? Uri.parse(uriLike) : Uri.file(uriLike);
  }
  if (uriLike && typeof uriLike === 'object' && typeof uriLike.scheme === 'string') {
    return Uri.from(uriLike);
  }
  return Uri.file(String(uriLike || ''));
}

function serializeDiagnosticForRpc(d) {
  const out = {
    range: d.range,
    message: String(d.message ?? ''),
    // Convert VS Code API 0-indexed severity (0=Error) to LSP 1-indexed (1=Error)
    severity: typeof d.severity === 'number' ? d.severity + 1 : 1,
  };
  if (d.source !== undefined && d.source !== '') out.source = d.source;
  if (d.code !== undefined) out.code = d.code;
  if (Array.isArray(d.tags)) out.tags = d.tags;
  if (Array.isArray(d.relatedInformation)) {
    out.relatedInformation = d.relatedInformation.map((ri) =>
      ri && typeof ri.toJSON === 'function' ? ri.toJSON() : ri
    );
  }
  return out;
}

function reviveHostDiagnostic(raw) {
  if (!raw || typeof raw !== 'object') return null;
  if (raw instanceof Diagnostic) return raw;
  const r = raw.range && raw.range.start && raw.range.end
    ? new Range(
        new Position(raw.range.start.line || 0, raw.range.start.character || 0),
        new Position(raw.range.end.line || 0, raw.range.end.character || 0)
      )
    : new Range(0, 0, 0, 0);
  const sev = typeof raw.severity === 'number'
    ? (raw.severity >= 1 && raw.severity <= 4 ? raw.severity - 1 : raw.severity)
    : 0;
  const diag = new Diagnostic(r, String(raw.message ?? ''), sev);
  if (raw.source !== undefined) diag.source = raw.source;
  if (raw.code !== undefined) diag.code = raw.code;
  if (Array.isArray(raw.tags)) diag.tags = raw.tags.slice();
  if (Array.isArray(raw.relatedInformation)) diag.relatedInformation = raw.relatedInformation.slice();
  return diag;
}

class DiagnosticCollection {
  constructor(name = '') {
    this.name = String(name || '');
    this._entries = new Map(); // uriStr -> { uri: Uri, diagnostics: Diagnostic[] }
    this._disposed = false;
    _diagnosticCollections.add(this);
  }

  _setSingle(uriLike, diagnostics, changedUris) {
    const uri = toUriObject(uriLike);
    const key = uri.toString();
    if (diagnostics === undefined || diagnostics === null) {
      if (this._entries.delete(key)) {
        changedUris.push(uri);
        rpc.fireAndForget('languages.clearDiagnostics', { name: this.name, uri: key });
      }
      return;
    }
    const list = Array.isArray(diagnostics) ? diagnostics.slice() : [];
    this._entries.set(key, { uri, diagnostics: list });
    changedUris.push(uri);
    const mappedDiagnostics = list.map(serializeDiagnosticForRpc);
    rpc.fireAndForget('languages.setDiagnostics', {
      name: this.name,
      uri: key,
      diagnostics: mappedDiagnostics,
    });
  }

  set(uriOrEntries, diagnostics) {
    if (this._disposed) return;
    const changedUris = [];
    if (Array.isArray(uriOrEntries)) {
      // Overload: set(entries: ReadonlyArray<[Uri, ReadonlyArray<Diagnostic> | undefined]>)
      const grouped = new Map();
      for (const pair of uriOrEntries) {
        if (!Array.isArray(pair) || pair.length === 0) continue;
        const u = toUriObject(pair[0]);
        const key = u.toString();
        const diags = pair[1];
        if (diags === undefined || diags === null) {
          grouped.set(key, { uri: u, diagnostics: undefined });
        } else {
          const prev = grouped.get(key);
          if (prev && Array.isArray(prev.diagnostics)) {
            prev.diagnostics.push(...diags);
          } else {
            grouped.set(key, { uri: u, diagnostics: Array.isArray(diags) ? diags.slice() : [] });
          }
        }
      }
      for (const entry of grouped.values()) {
        this._setSingle(entry.uri, entry.diagnostics, changedUris);
      }
    } else if (uriOrEntries !== undefined && uriOrEntries !== null) {
      this._setSingle(uriOrEntries, diagnostics, changedUris);
    }
    if (changedUris.length > 0) {
      _onDidChangeDiagnostics.fire({ uris: changedUris });
    }
  }

  delete(uriLike) {
    if (this._disposed || !uriLike) return;
    const uri = toUriObject(uriLike);
    const key = uri.toString();
    const had = this._entries.delete(key);
    rpc.fireAndForget('languages.clearDiagnostics', { name: this.name, uri: key });
    if (had) {
      _onDidChangeDiagnostics.fire({ uris: [uri] });
    }
  }

  clear() {
    const uris = Array.from(this._entries.values()).map((e) => e.uri);
    this._entries.clear();
    rpc.fireAndForget('languages.clearAllDiagnostics', { name: this.name });
    if (uris.length > 0) {
      _onDidChangeDiagnostics.fire({ uris });
    }
  }

  get(uriLike) {
    if (!uriLike) return undefined;
    const key = toUriObject(uriLike).toString();
    const entry = this._entries.get(key);
    return entry ? entry.diagnostics.slice() : undefined;
  }

  has(uriLike) {
    if (!uriLike) return false;
    const key = toUriObject(uriLike).toString();
    return this._entries.has(key);
  }

  forEach(callback, thisArg) {
    if (typeof callback !== 'function') return;
    for (const entry of this._entries.values()) {
      callback.call(thisArg, entry.uri, entry.diagnostics.slice(), this);
    }
  }

  [Symbol.iterator]() {
    const entries = Array.from(this._entries.values()).map((e) => [e.uri, e.diagnostics.slice()]);
    return entries[Symbol.iterator]();
  }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    this.clear();
    _diagnosticCollections.delete(this);
  }
}

// --- Glob & DocumentSelector Matching (VS Code languageSelector parity) ---

function escapeRegExpChar(ch) {
  if ('\\^$.|+()[]{}'.indexOf(ch) !== -1) {
    return '\\' + ch;
  }
  return ch;
}

function globToRegExpSource(glob) {
  let out = '';
  let i = 0;
  const len = glob.length;
  while (i < len) {
    const ch = glob[i];
    if (ch === '*') {
      if (glob[i + 1] === '*') {
        if (glob[i + 2] === '/') {
          out += '(?:.*/)?';
          i += 3;
          continue;
        }
        out += '.*';
        i += 2;
        continue;
      }
      out += '[^/]*';
      i += 1;
      continue;
    }
    if (ch === '?') {
      out += '[^/]';
      i += 1;
      continue;
    }
    if (ch === '{') {
      let depth = 1;
      let j = i + 1;
      const parts = [];
      let cur = '';
      while (j < len && depth > 0) {
        const c = glob[j];
        if (c === '{') {
          depth++;
          cur += c;
        } else if (c === '}') {
          depth--;
          if (depth === 0) {
            parts.push(cur);
          } else {
            cur += c;
          }
        } else if (c === ',' && depth === 1) {
          parts.push(cur);
          cur = '';
        } else {
          cur += c;
        }
        j++;
      }
      if (depth === 0 && parts.length > 0) {
        out += '(?:' + parts.map(globToRegExpSource).join('|') + ')';
        i = j;
        continue;
      }
      out += '\\{';
      i += 1;
      continue;
    }
    if (ch === '[') {
      const closeIdx = glob.indexOf(']', i + 1);
      if (closeIdx !== -1) {
        let inner = glob.slice(i + 1, closeIdx);
        if (inner.startsWith('!') || inner.startsWith('^')) {
          inner = '^' + inner.slice(1);
        }
        out += '[' + inner + ']';
        i = closeIdx + 1;
        continue;
      }
      out += '\\[';
      i += 1;
      continue;
    }
    out += escapeRegExpChar(ch);
    i += 1;
  }
  return out;
}

function normalizeSlashPath(p) {
  return String(p || '').split('\\').join('/');
}

function matchGlobPattern(pattern, candidateFsPath) {
  if (!pattern || !candidateFsPath) {
    return false;
  }
  const isWin = typeof process !== 'undefined' && process.platform === 'win32';
  let normCandidate = normalizeSlashPath(candidateFsPath);

  if (pattern instanceof RelativePattern || (typeof pattern === 'object' && typeof pattern.pattern === 'string' && (pattern.base || pattern.baseUri))) {
    const baseStr = pattern.baseUri
      ? normalizeSlashPath(pattern.baseUri.fsPath || pattern.baseUri.path || '')
      : normalizeSlashPath(pattern.base || '');
    const trimmedBase = baseStr.replace(/\/+$/, '');
    const cmpCand = isWin ? normCandidate.toLowerCase() : normCandidate;
    const cmpBase = isWin ? trimmedBase.toLowerCase() : trimmedBase;
    if (!cmpCand.startsWith(cmpBase + '/') && cmpCand !== cmpBase) {
      return false;
    }
    const rel = normCandidate.slice(trimmedBase.length).replace(/^\/+/, '');
    try {
      const re = new RegExp('^' + globToRegExpSource(normalizeSlashPath(pattern.pattern)) + '$', isWin ? 'i' : '');
      return re.test(rel);
    } catch (_) {
      return false;
    }
  }

  const patStr = normalizeSlashPath(String(pattern));
  if (patStr === normCandidate || (isWin && patStr.toLowerCase() === normCandidate.toLowerCase())) {
    return true;
  }
  let re;
  try {
    re = new RegExp('^' + globToRegExpSource(patStr) + '$', isWin ? 'i' : '');
  } catch (_) {
    return false;
  }
  if (re.test(normCandidate)) {
    return true;
  }
  // Also match against basename if pattern has no slash (e.g. '*.ts' or 'Makefile')
  if (patStr.indexOf('/') === -1) {
    const slashIdx = normCandidate.lastIndexOf('/');
    const baseName = slashIdx !== -1 ? normCandidate.slice(slashIdx + 1) : normCandidate;
    return re.test(baseName);
  }
  return false;
}

function scoreFilter(selector, document) {
  if (!selector || !document) {
    return 0;
  }
  if (Array.isArray(selector)) {
    let best = 0;
    for (const inner of selector) {
      const s = scoreFilter(inner, document);
      if (s === 10) return 10;
      if (s > best) best = s;
    }
    return best;
  }

  const docLang = document.languageId || '';
  const docUri = document.uri ? toUriObject(document.uri) : null;
  const docScheme = docUri ? docUri.scheme : '';
  const docFsPath = document.fileName || (docUri ? (docUri.fsPath || docUri.path) : '');
  const docNotebookType = document.notebookType || (document.notebook && document.notebook.notebookType) || undefined;

  if (typeof selector === 'string') {
    if (selector === '*') return 5;
    return selector === docLang ? 10 : 0;
  }

  if (typeof selector !== 'object') {
    return 0;
  }

  const { language, scheme, pattern, notebookType } = selector;
  if (!language && !scheme && !pattern && !notebookType) {
    return 0;
  }

  let ret = 0;

  if (scheme) {
    if (scheme === '*') {
      ret = 5;
    } else if (scheme === docScheme) {
      ret = 10;
    } else {
      return 0;
    }
  }

  if (language) {
    if (language === docLang) {
      ret = 10;
    } else if (language === '*') {
      ret = Math.max(ret, 5);
    } else {
      return 0;
    }
  }

  if (notebookType) {
    if (notebookType === docNotebookType) {
      ret = 10;
    } else if (notebookType === '*') {
      ret = Math.max(ret, 5);
    } else {
      return 0;
    }
  }

  if (pattern) {
    const rawPattern = typeof pattern === 'string' ? pattern : (pattern && pattern.pattern);
    if (typeof pattern === 'string' && normalizeSlashPath(pattern) === normalizeSlashPath(docFsPath)) {
      ret = 10;
    } else if (rawPattern && matchGlobPattern(pattern, docFsPath)) {
      ret = Math.max(ret, 5);
    } else {
      return 0;
    }
  }

  return ret;
}

function serializeDocumentFilter(filter) {
  if (typeof filter === 'string') {
    return { language: filter };
  }
  if (!filter || typeof filter !== 'object') {
    return { language: '*' };
  }
  const out = {};
  if (typeof filter.language === 'string') out.language = filter.language;
  if (typeof filter.scheme === 'string') out.scheme = filter.scheme;
  if (typeof filter.notebookType === 'string') out.notebookType = filter.notebookType;
  if (filter.pattern !== undefined) {
    out.pattern = filter.pattern && typeof filter.pattern.toJSON === 'function'
      ? filter.pattern.toJSON()
      : String(filter.pattern);
  }
  return out;
}

function normalizeSelector(selector) {
  if (typeof selector === 'string') {
    return {
      selector,
      documentSelector: [{ language: selector }],
    };
  }
  if (Array.isArray(selector)) {
    const filters = selector.map(serializeDocumentFilter);
    let legacy = '*';
    if (filters.length === 1 && filters[0].language) {
      legacy = filters[0].language;
    }
    return { selector: legacy, documentSelector: filters };
  }
  if (selector && typeof selector === 'object') {
    const filter = serializeDocumentFilter(selector);
    return {
      selector: filter.language || '*',
      documentSelector: [filter],
    };
  }
  return { selector: '*', documentSelector: [{ language: '*' }] };
}

function serializeRegExpLike(val) {
  if (val instanceof RegExp) {
    return { pattern: val.source, flags: val.flags };
  }
  return val;
}

function serializeLanguageConfiguration(config) {
  if (!config || typeof config !== 'object') {
    return {};
  }
  const out = {};
  if (config.comments) out.comments = config.comments;
  if (config.brackets) out.brackets = config.brackets;
  if (config.wordPattern) out.wordPattern = serializeRegExpLike(config.wordPattern);
  if (config.indentationRules) {
    out.indentationRules = {
      decreaseIndentPattern: serializeRegExpLike(config.indentationRules.decreaseIndentPattern),
      increaseIndentPattern: serializeRegExpLike(config.indentationRules.increaseIndentPattern),
      indentNextLinePattern: serializeRegExpLike(config.indentationRules.indentNextLinePattern),
      unIndentedLinePattern: serializeRegExpLike(config.indentationRules.unIndentedLinePattern),
    };
  }
  if (Array.isArray(config.onEnterRules)) {
    out.onEnterRules = config.onEnterRules.map((rule) => ({
      beforeText: serializeRegExpLike(rule.beforeText),
      afterText: serializeRegExpLike(rule.afterText),
      previousLineText: serializeRegExpLike(rule.previousLineText),
      action: rule.action,
    }));
  }
  if (Array.isArray(config.__electricCharacterSupport)) {
    out.__electricCharacterSupport = config.__electricCharacterSupport;
  }
  if (Array.isArray(config.autoClosingPairs)) {
    out.autoClosingPairs = config.autoClosingPairs;
  }
  if (Array.isArray(config.surroundingPairs)) {
    out.surroundingPairs = config.surroundingPairs;
  }
  if (config.folding) {
    out.folding = {
      offSide: Boolean(config.folding.offSide),
      markers: config.folding.markers
        ? {
            start: serializeRegExpLike(config.folding.markers.start),
            end: serializeRegExpLike(config.folding.markers.end),
          }
        : undefined,
    };
  }
  return out;
}

class LanguageStatusItemProxy {
  constructor(id, selector) {
    this._handle = `lang_status_${nextLanguageStatusId++}`;
    this.id = String(id || this._handle);
    this._selector = selector;
    this._name = undefined;
    this._text = '';
    this._detail = undefined;
    this._busy = false;
    this._command = undefined;
    this._severity = LanguageStatusSeverity.Information;
    this._accessibilityInformation = undefined;
    this._disposed = false;
    this._sync();
  }

  _sync() {
    if (this._disposed) return;
    const norm = normalizeSelector(this._selector);
    rpc.fireAndForget('languages.setLanguageStatusItem', {
      handle: this._handle,
      id: this.id,
      name: this._name,
      selector: norm.documentSelector,
      text: this._text,
      detail: this._detail,
      busy: this._busy,
      command: this._command,
      severity: this._severity,
      accessibilityInformation: this._accessibilityInformation,
    });
  }

  get selector() { return this._selector; }
  set selector(v) { this._selector = v; this._sync(); }

  get name() { return this._name; }
  set name(v) { this._name = v; this._sync(); }

  get text() { return this._text; }
  set text(v) { this._text = String(v ?? ''); this._sync(); }

  get detail() { return this._detail; }
  set detail(v) { this._detail = v; this._sync(); }

  get busy() { return this._busy; }
  set busy(v) { this._busy = Boolean(v); this._sync(); }

  get command() { return this._command; }
  set command(v) { this._command = v; this._sync(); }

  get severity() { return this._severity; }
  set severity(v) { this._severity = v; this._sync(); }

  get accessibilityInformation() { return this._accessibilityInformation; }
  set accessibilityInformation(v) { this._accessibilityInformation = v; this._sync(); }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    rpc.fireAndForget('languages.disposeLanguageStatusItem', { handle: this._handle, id: this.id });
  }
}

const DEFAULT_BUILT_IN_LANGUAGES = [
  'plaintext', 'rust', 'typescript', 'typescriptreact', 'javascript', 'javascriptreact',
  'json', 'jsonc', 'python', 'go', 'c', 'cpp', 'csharp', 'java', 'html', 'css', 'scss',
  'less', 'markdown', 'yaml', 'toml', 'xml', 'sql', 'shellscript', 'powershell', 'dockerfile',
];

const languages = {
  onDidChangeDiagnostics: _onDidChangeDiagnostics.event,

  createDiagnosticCollection(name) {
    return new DiagnosticCollection(name);
  },

  getDiagnostics(resource) {
    if (resource !== undefined && resource !== null) {
      const key = toUriObject(resource).toString();
      const merged = [];
      const hostList = _hostDiagnostics.get(key);
      if (Array.isArray(hostList)) {
        merged.push(...hostList);
      }
      for (const col of _diagnosticCollections) {
        const entry = col._entries.get(key);
        if (entry && Array.isArray(entry.diagnostics)) {
          merged.push(...entry.diagnostics);
        }
      }
      return merged;
    }

    const byKey = new Map();
    for (const [key, list] of _hostDiagnostics.entries()) {
      if (list.length > 0) {
        byKey.set(key, { uri: toUriObject(key), diagnostics: list.slice() });
      }
    }
    for (const col of _diagnosticCollections) {
      for (const [key, entry] of col._entries.entries()) {
        const existing = byKey.get(key);
        if (existing) {
          existing.diagnostics.push(...entry.diagnostics);
        } else if (entry.diagnostics.length > 0) {
          byKey.set(key, { uri: entry.uri, diagnostics: entry.diagnostics.slice() });
        }
      }
    }
    return Array.from(byKey.values()).map((e) => [e.uri, e.diagnostics]);
  },

  match(selector, document) {
    return scoreFilter(selector, document);
  },

  async getLanguages() {
    const res = await rpc.call('languages.getLanguages', {});
    if (Array.isArray(res) && res.length > 0) {
      return res;
    }
    return DEFAULT_BUILT_IN_LANGUAGES.slice();
  },

  async setTextDocumentLanguage(document, languageId) {
    const uri = document && document.uri ? toUriObject(document.uri) : toUriObject(document);
    const lang = String(languageId || 'plaintext');
    const res = await rpc.call('languages.setTextDocumentLanguage', {
      uri: uri.toString(),
      languageId: lang,
    });
    const ws = require('./workspace');
    if (res && typeof res === 'object' && res.uri) {
      return ws._upsertDocumentProxy(res);
    }
    if (document && typeof document === 'object') {
      document.languageId = lang;
      if (typeof ws._getDocumentProxy === 'function') {
        const cached = ws._getDocumentProxy(uri);
        if (cached) cached.languageId = lang;
      }
      return document;
    }
    return ws._getDocumentProxy ? ws._getDocumentProxy(uri) : undefined;
  },

  setLanguageConfiguration(language, configuration) {
    const lang = String(language || '');
    const id = `langcfg_${nextProviderId++}`;
    rpc.fireAndForget('languages.setLanguageConfiguration', {
      id,
      language: lang,
      configuration: serializeLanguageConfiguration(configuration),
    });
    return new Disposable(() => {
      rpc.fireAndForget('languages.clearLanguageConfiguration', { id, language: lang });
    });
  },

  createLanguageStatusItem(id, selector) {
    return new LanguageStatusItemProxy(id, selector);
  },

  registerCompletionItemProvider(selector, provider, ...triggerCharacters) {
    const id = `completion_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Completion', id, provider, ['provideCompletionItems', 'resolveCompletionItem'], {
      ...norm,
      triggerCharacters,
    });
  },

  registerHoverProvider(selector, provider) {
    const id = `hover_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Hover', id, provider, ['provideHover'], norm);
  },

  registerDefinitionProvider(selector, provider) {
    const id = `definition_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Definition', id, provider, ['provideDefinition'], norm);
  },

  registerDeclarationProvider(selector, provider) {
    const id = `declaration_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Declaration', id, provider, ['provideDeclaration'], norm);
  },

  registerDocumentFormattingEditProvider(selector, provider) {
    const id = `formatting_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentFormatting', id, provider, ['provideDocumentFormattingEdits'], norm);
  },

  registerDocumentRangeFormattingEditProvider(selector, provider) {
    const id = `rangeformatting_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentRangeFormatting', id, provider, ['provideDocumentRangeFormattingEdits'], norm);
  },

  registerOnTypeFormattingEditProvider(selector, provider, firstTriggerCharacter, ...moreTriggerCharacter) {
    const id = `ontypeformatting_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    const triggerCharacters = [firstTriggerCharacter, ...moreTriggerCharacter].filter((c) => typeof c === 'string');
    return rpc.registerObjectProxy('OnTypeFormatting', id, provider, ['provideOnTypeFormattingEdits'], {
      ...norm,
      triggerCharacters,
    });
  },

  registerCodeActionsProvider(selector, provider, metadata = {}) {
    const id = `codeaction_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('CodeAction', id, provider, ['provideCodeActions', 'resolveCodeAction'], {
      ...norm,
      providedCodeActionKinds: metadata.providedCodeActionKinds || [],
      metadata,
    });
  },

  registerReferenceProvider(selector, provider) {
    const id = `references_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('References', id, provider, ['provideReferences'], norm);
  },

  registerSignatureHelpProvider(selector, provider, ...triggerCharactersOrMeta) {
    const id = `sighelp_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    let triggerCharacters = [];
    let retriggerCharacters = [];
    if (
      triggerCharactersOrMeta.length === 1 &&
      triggerCharactersOrMeta[0] &&
      typeof triggerCharactersOrMeta[0] === 'object'
    ) {
      triggerCharacters = Array.isArray(triggerCharactersOrMeta[0].triggerCharacters)
        ? triggerCharactersOrMeta[0].triggerCharacters
        : [];
      retriggerCharacters = Array.isArray(triggerCharactersOrMeta[0].retriggerCharacters)
        ? triggerCharactersOrMeta[0].retriggerCharacters
        : [];
    } else {
      triggerCharacters = triggerCharactersOrMeta.filter((c) => typeof c === 'string');
    }
    return rpc.registerObjectProxy('SignatureHelp', id, provider, ['provideSignatureHelp'], {
      ...norm,
      triggerCharacters,
      metadata: { triggerCharacters, retriggerCharacters },
    });
  },

  registerImplementationProvider(selector, provider) {
    const id = `impl_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Implementation', id, provider, ['provideImplementation'], norm);
  },

  registerTypeDefinitionProvider(selector, provider) {
    const id = `typedef_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('TypeDefinition', id, provider, ['provideTypeDefinition'], norm);
  },

  registerRenameProvider(selector, provider) {
    const id = `rename_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Rename', id, provider, ['provideRenameEdits', 'prepareRename'], norm);
  },

  registerDocumentSemanticTokensProvider(selector, provider, legend) {
    const id = `semtok_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('SemanticTokens', id, provider, ['provideDocumentSemanticTokens', 'provideDocumentSemanticTokensEdits'], {
      ...norm,
      legend: legend || { tokenTypes: [], tokenModifiers: [] },
    });
  },

  registerDocumentRangeSemanticTokensProvider(selector, provider, legend) {
    const id = `rangesemtok_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentRangeSemanticTokens', id, provider, ['provideDocumentRangeSemanticTokens'], {
      ...norm,
      legend: legend || { tokenTypes: [], tokenModifiers: [] },
    });
  },

  registerInlayHintsProvider(selector, provider) {
    const id = `inlay_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('InlayHints', id, provider, ['provideInlayHints', 'resolveInlayHint'], norm);
  },

  registerCodeLensProvider(selector, provider) {
    const id = `codelens_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('CodeLens', id, provider, ['provideCodeLenses', 'resolveCodeLens'], norm);
  },

  registerDocumentLinkProvider(selector, provider) {
    const id = `doclink_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentLink', id, provider, ['provideDocumentLinks', 'resolveDocumentLink'], norm);
  },

  registerCallHierarchyProvider(selector, provider) {
    const id = `callhier_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('CallHierarchy', id, provider, ['prepareCallHierarchy', 'provideCallHierarchyIncomingCalls', 'provideCallHierarchyOutgoingCalls'], norm);
  },

  registerTypeHierarchyProvider(selector, provider) {
    const id = `typehier_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('TypeHierarchy', id, provider, ['prepareTypeHierarchy', 'provideTypeHierarchySupertypes', 'provideTypeHierarchySubtypes'], norm);
  },

  registerDocumentSymbolProvider(selector, provider, meta) {
    const id = `docsymbol_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentSymbol', id, provider, ['provideDocumentSymbols'], {
      ...norm,
      metadata: meta || {},
    });
  },

  registerWorkspaceSymbolProvider(provider) {
    const id = `wssymbol_${nextProviderId++}`;
    return rpc.registerObjectProxy('WorkspaceSymbol', id, provider, ['provideWorkspaceSymbols', 'resolveWorkspaceSymbol'], {
      selector: '*',
      documentSelector: [{ language: '*' }],
    });
  },

  registerDocumentHighlightProvider(selector, provider) {
    const id = `dochighlight_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentHighlight', id, provider, ['provideDocumentHighlights'], norm);
  },

  registerFoldingRangeProvider(selector, provider) {
    const id = `folding_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('FoldingRange', id, provider, ['provideFoldingRanges'], norm);
  },

  registerSelectionRangeProvider(selector, provider) {
    const id = `selrange_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('SelectionRange', id, provider, ['provideSelectionRanges'], norm);
  },

  registerLinkedEditingRangeProvider(selector, provider) {
    const id = `linkededit_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('LinkedEditingRange', id, provider, ['provideLinkedEditingRanges'], norm);
  },

  registerColorProvider(selector, provider) {
    const id = `color_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('Color', id, provider, ['provideDocumentColors', 'provideColorPresentations'], norm);
  },

  registerEvaluatableExpressionProvider(selector, provider) {
    const id = `evalexpr_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('EvaluatableExpression', id, provider, ['provideEvaluatableExpression'], norm);
  },

  registerInlineValuesProvider(selector, provider) {
    const id = `inlineval_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('InlineValues', id, provider, ['provideInlineValues'], norm);
  },

  registerDocumentDropEditProvider(selector, provider, metadata) {
    const id = `dropedit_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentDropEdit', id, provider, ['provideDocumentDropEdits'], {
      ...norm,
      metadata: metadata || {},
    });
  },

  registerDocumentPasteEditProvider(selector, provider, metadata) {
    const id = `pasteedit_${nextProviderId++}`;
    const norm = normalizeSelector(selector);
    return rpc.registerObjectProxy('DocumentPasteEdit', id, provider, ['prepareDocumentPaste', 'provideDocumentPasteEdits'], {
      ...norm,
      metadata: metadata || {},
    });
  },

  async format(documentOrUri, options = { tabSize: 4, insertSpaces: true }) {
    const uri = (documentOrUri && documentOrUri.uri) ? documentOrUri.uri.toString() : (documentOrUri ? documentOrUri.toString() : '');
    const languageId = (documentOrUri && documentOrUri.languageId) ? documentOrUri.languageId : '*';
    return await rpc.call('languages.format', {
      uri,
      languageId,
      options,
    });
  },

  async codeAction(documentOrUri, range, context = { diagnostics: [] }) {
    const uri = (documentOrUri && documentOrUri.uri) ? documentOrUri.uri.toString() : (documentOrUri ? documentOrUri.toString() : '');
    const languageId = (documentOrUri && documentOrUri.languageId) ? documentOrUri.languageId : '*';
    return await rpc.call('languages.codeAction', {
      uri,
      languageId,
      range,
      context,
    });
  },
};

rpc.createEvent('languages.onDidChangeDiagnostics')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const changedUris = [];
  if (payload.diagnosticsByUri && typeof payload.diagnosticsByUri === 'object') {
    for (const [uriStr, rawList] of Object.entries(payload.diagnosticsByUri)) {
      const uriObj = toUriObject(uriStr);
      const key = uriObj.toString();
      if (Array.isArray(rawList) && rawList.length > 0) {
        _hostDiagnostics.set(key, rawList.map(reviveHostDiagnostic).filter(Boolean));
      } else {
        _hostDiagnostics.delete(key);
      }
      changedUris.push(uriObj);
    }
  } else if (typeof payload.uri === 'string') {
    const uriObj = toUriObject(payload.uri);
    const key = uriObj.toString();
    if (Array.isArray(payload.diagnostics) && payload.diagnostics.length > 0) {
      _hostDiagnostics.set(key, payload.diagnostics.map(reviveHostDiagnostic).filter(Boolean));
    } else {
      _hostDiagnostics.delete(key);
    }
    changedUris.push(uriObj);
  } else if (Array.isArray(payload.uris)) {
    for (const u of payload.uris) {
      changedUris.push(toUriObject(u));
    }
  }
  if (changedUris.length > 0) {
    _onDidChangeDiagnostics.fire({ uris: changedUris });
  }
});

module.exports = languages;
