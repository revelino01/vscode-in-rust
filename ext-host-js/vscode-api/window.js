// vscode.window API implementation

const rpc = require('../rpc-bridge');
const {
  StatusBarAlignment,
  Disposable,
  EventEmitter,
  Position,
  Range,
  Selection,
  WorkspaceEdit,
  LogLevel,
  DataTransfer,
  Uri,
  CancellationTokenSource,
  ColorThemeKind,
  TabInputText,
  TabInputTextDiff,
  TabInputCustom,
  TabInputWebview,
  TabInputNotebook,
  TabInputNotebookDiff,
  TabInputTerminal,
  QuickPickItemKind,
} = require('./types');
const workspace = require('./workspace');

function serializeWebviewOptions(options) {
  if (!options || typeof options !== 'object') return {};
  const copy = { ...options };
  if (Array.isArray(options.localResourceRoots)) {
    copy.localResourceRoots = options.localResourceRoots.map((entry) => {
      if (typeof entry === 'string') return entry;
      if (entry && typeof entry === 'object') {
        return entry.fsPath || entry.path || (typeof entry.toString === 'function' ? entry.toString() : '');
      }
      return '';
    }).filter(Boolean);
  }
  return copy;
}

function toWebviewResourceUri(uri) {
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
}

function serializeColorOrThemeColor(val) {
  if (val === undefined || val === null) return undefined;
  if (typeof val === 'string') return val;
  if (typeof val === 'object' && typeof val.id === 'string') return { id: val.id };
  return String(val);
}

function serializeTooltip(val) {
  if (val === undefined || val === null) return undefined;
  if (typeof val === 'string') return val;
  if (typeof val === 'object' && typeof val.value === 'string') return val.value;
  return String(val);
}

function serializeCommand(cmd) {
  if (cmd === undefined || cmd === null) return undefined;
  if (typeof cmd === 'string') return cmd;
  if (typeof cmd === 'object' && typeof cmd.command === 'string') {
    return {
      title: String(cmd.title ?? ''),
      command: cmd.command,
      ...(Array.isArray(cmd.arguments) ? { arguments: cmd.arguments } : {}),
    };
  }
  return undefined;
}

function serializeIconPath(iconPath) {
  if (!iconPath) return undefined;
  if (typeof iconPath === 'string') return iconPath;
  if (iconPath instanceof Uri) return iconPath.toString();
  if (typeof iconPath === 'object') {
    if (typeof iconPath.id === 'string') {
      return { id: iconPath.id, ...(iconPath.color ? { color: serializeColorOrThemeColor(iconPath.color) } : {}) };
    }
    if (iconPath.light || iconPath.dark) {
      return {
        light: serializeIconPath(iconPath.light),
        dark: serializeIconPath(iconPath.dark),
      };
    }
    if (typeof iconPath.toString === 'function') return iconPath.toString();
  }
  return undefined;
}

function serializeQuickInputButtons(buttons) {
  if (!Array.isArray(buttons)) return [];
  return buttons.map((btn, idx) => ({
    index: idx,
    iconPath: serializeIconPath(btn && btn.iconPath),
    tooltip: btn && btn.tooltip ? String(btn.tooltip) : undefined,
  }));
}

function serializeQuickPickItem(item) {
  if (typeof item === 'string') {
    return { label: item };
  }
  if (!item || typeof item !== 'object') {
    return { label: String(item ?? '') };
  }
  const out = {
    label: String(item.label ?? ''),
  };
  if (item.kind !== undefined) out.kind = item.kind;
  if (item.iconPath !== undefined) out.iconPath = serializeIconPath(item.iconPath);
  if (item.description !== undefined) out.description = String(item.description);
  if (item.detail !== undefined) out.detail = String(item.detail);
  if (item.picked !== undefined) out.picked = Boolean(item.picked);
  if (item.alwaysShow !== undefined) out.alwaysShow = Boolean(item.alwaysShow);
  if (Array.isArray(item.buttons)) out.buttons = serializeQuickInputButtons(item.buttons);
  return out;
}

function serializeDialogOptions(options) {
  if (!options || typeof options !== 'object') return {};
  const out = {};
  if (options.defaultUri) {
    out.defaultUri = workspace._uriFromInput(options.defaultUri).toString();
  }
  if (typeof options.openLabel === 'string') out.openLabel = options.openLabel;
  if (typeof options.saveLabel === 'string') out.saveLabel = options.saveLabel;
  if (typeof options.title === 'string') out.title = options.title;
  if (typeof options.canSelectFiles === 'boolean') out.canSelectFiles = options.canSelectFiles;
  if (typeof options.canSelectFolders === 'boolean') out.canSelectFolders = options.canSelectFolders;
  if (typeof options.canSelectMany === 'boolean') out.canSelectMany = options.canSelectMany;
  if (options.filters && typeof options.filters === 'object') out.filters = options.filters;
  return out;
}

function serializeDecorationRenderOptions(options) {
  if (!options || typeof options !== 'object') return {};
  const clean = {};
  for (const [k, v] of Object.entries(options)) {
    if (v === undefined || typeof v === 'function') continue;
    if (v instanceof Uri) {
      clean[k] = v.toString();
    } else if (v && typeof v === 'object' && !Array.isArray(v)) {
      clean[k] = serializeDecorationRenderOptions(v);
    } else {
      clean[k] = v;
    }
  }
  return clean;
}

class StatusBarItemProxy {
  constructor(id, alignment, priority) {
    this.id = id;
    this.alignment = alignment;
    this.priority = priority;
    this._name = undefined;
    this._text = '';
    this._tooltip = undefined;
    this._command = undefined;
    this._color = undefined;
    this._backgroundColor = undefined;
    this._accessibilityInformation = undefined;
    this._visible = false;
  }

  get name() { return this._name; }
  set name(val) {
    this._name = val;
    this._sync();
  }

  get text() { return this._text; }
  set text(val) {
    this._text = val;
    this._sync();
  }

  get tooltip() { return this._tooltip; }
  set tooltip(val) {
    this._tooltip = val;
    this._sync();
  }

  get color() { return this._color; }
  set color(val) {
    this._color = val;
    this._sync();
  }

  get backgroundColor() { return this._backgroundColor; }
  set backgroundColor(val) {
    this._backgroundColor = val;
    this._sync();
  }

  get command() { return this._command; }
  set command(val) {
    this._command = val;
    this._sync();
  }

  get accessibilityInformation() { return this._accessibilityInformation; }
  set accessibilityInformation(val) {
    this._accessibilityInformation = val;
    this._sync();
  }

  show() {
    this._visible = true;
    this._sync();
  }

  hide() {
    this._visible = false;
    rpc.fireAndForget('window.hideStatusBarItem', { id: this.id });
  }

  dispose() {
    this.hide();
  }

  _sync() {
    if (this._visible) {
      rpc.fireAndForget('window.setStatusBarItem', {
        id: this.id,
        name: this._name,
        text: this._text,
        tooltip: serializeTooltip(this._tooltip),
        command: serializeCommand(this._command),
        color: serializeColorOrThemeColor(this._color),
        backgroundColor: serializeColorOrThemeColor(this._backgroundColor),
        accessibilityInformation: this._accessibilityInformation,
        alignment: this.alignment,
        priority: this.priority,
      });
    }
  }
}

class OutputChannelProxy {
  constructor(id, name, languageId = null, log = false) {
    this._id = id;
    this._name = name;
    this._languageId = languageId;
    this._log = log;
    this._logLevel = LogLevel.Info;
    this._onDidChangeLogLevel = new EventEmitter();
    this.onDidChangeLogLevel = this._onDidChangeLogLevel.event;
    this._disposed = false;
  }

  get name() {
    return this._name;
  }

  get logLevel() {
    return this._logLevel;
  }

  setLogLevel(level) {
    if (this._disposed) return;
    this._logLevel = Number(level);
    rpc.fireAndForget('window.setOutputChannelLogLevel', {
      id: this._id,
      name: this._name,
      logLevel: this._logLevel,
    });
    this._onDidChangeLogLevel.fire(this._logLevel);
  }

  _emitLog(level, prefix, message) {
    if (this._disposed) return;
    if (this._log) {
      rpc.fireAndForget('window.logOutputChannelMessage', {
        id: this._id,
        name: this._name,
        level,
        message: String(message ?? ''),
      });
      return;
    }
    this.appendLine(`[${prefix}] ${message ?? ''}`);
  }

  append(value) {
    if (this._disposed) return;
    rpc.fireAndForget('window.appendOutputChannel', {
      id: this._id,
      name: this._name,
      value: String(value ?? ''),
    });
  }

  appendLine(value) {
    if (this._disposed) return;
    rpc.fireAndForget('window.appendOutputChannel', {
      id: this._id,
      name: this._name,
      value: `${value ?? ''}\n`,
    });
  }

  replace(value) {
    if (this._disposed) return;
    rpc.fireAndForget('window.replaceOutputChannel', {
      id: this._id,
      name: this._name,
      value: String(value ?? ''),
    });
  }

  clear() {
    if (this._disposed) return;
    rpc.fireAndForget('window.clearOutputChannel', {
      id: this._id,
      name: this._name,
    });
  }

  show(columnOrPreserveFocus, preserveFocus) {
    if (this._disposed) return;
    let resolvedPreserveFocus = false;
    let viewColumn = null;
    if (typeof columnOrPreserveFocus === 'boolean') {
      resolvedPreserveFocus = columnOrPreserveFocus;
    } else if (typeof columnOrPreserveFocus === 'number') {
      viewColumn = columnOrPreserveFocus;
      resolvedPreserveFocus = Boolean(preserveFocus);
    } else if (preserveFocus !== undefined) {
      resolvedPreserveFocus = Boolean(preserveFocus);
    }
    rpc.fireAndForget('window.showOutputChannel', {
      id: this._id,
      name: this._name,
      preserveFocus: resolvedPreserveFocus,
      viewColumn,
    });
  }

  hide() {
    if (this._disposed) return;
    rpc.fireAndForget('window.hideOutputChannel', {
      id: this._id,
      name: this._name,
    });
  }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    rpc.fireAndForget('window.disposeOutputChannel', {
      id: this._id,
      name: this._name,
    });
  }

  trace(message) {
    this._emitLog(LogLevel.Trace, 'trace', message);
  }

  debug(message) {
    this._emitLog(LogLevel.Debug, 'debug', message);
  }

  info(message) {
    this._emitLog(LogLevel.Info, 'info', message);
  }

  warn(message) {
    this._emitLog(LogLevel.Warning, 'warn', message);
  }

  error(message) {
    this._emitLog(LogLevel.Error, 'error', message);
  }
}

function toSelection(raw) {
  if (!raw || typeof raw !== 'object') {
    return new Selection(0, 0, 0, 0);
  }
  const a = raw.anchor || raw.start || { line: 0, character: 0 };
  const b = raw.active || raw.end || a;
  return new Selection(
    new Position(a.line || 0, a.character || 0),
    new Position(b.line || 0, b.character || 0)
  );
}

function toRange(raw) {
  if (!raw || typeof raw !== 'object') {
    return new Range(0, 0, 0, 0);
  }
  const s = raw.start || { line: 0, character: 0 };
  const e = raw.end || s;
  return new Range(
    new Position(s.line || 0, s.character || 0),
    new Position(e.line || 0, e.character || 0)
  );
}

class TextEditorProxy {
  constructor(raw) {
    this.id = raw.id || `editor_${Date.now()}`;
    const docRaw = raw.document || {};
    this.document = typeof workspace._upsertDocumentProxy === 'function'
      ? (workspace._upsertDocumentProxy(docRaw) || new workspace._TextDocumentProxy(docRaw))
      : new workspace._TextDocumentProxy(docRaw);
    this._selection = toSelection(raw.selection);
    this._selections = Array.isArray(raw.selections) && raw.selections.length > 0
      ? raw.selections.map(toSelection)
      : [this._selection];
    this.visibleRanges = Array.isArray(raw.visibleRanges)
      ? raw.visibleRanges.map(toRange)
      : [new Range(0, 0, Math.max(0, this.document.lineCount - 1), 0)];
    this.viewColumn = typeof raw.viewColumn === 'number' ? raw.viewColumn : 1;
    this._options = raw.options || {};
  }

  get selection() {
    return this._selection;
  }

  set selection(val) {
    this._selection = toSelection(val);
    this._selections = [this._selection];
    rpc.fireAndForget('window.setTextEditorSelections', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      selections: this._selections,
    });
  }

  get selections() {
    return this._selections;
  }

  set selections(val) {
    const list = Array.isArray(val) && val.length > 0 ? val.map(toSelection) : [new Selection(0, 0, 0, 0)];
    this._selections = list;
    this._selection = list[0];
    rpc.fireAndForget('window.setTextEditorSelections', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      selections: this._selections,
    });
  }

  get options() {
    return this._options;
  }

  set options(val) {
    this._options = val || {};
    rpc.fireAndForget('window.setTextEditorOptions', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      options: this._options,
    });
  }

  async edit(callback, options) {
    if (typeof callback !== 'function') {
      return false;
    }
    const coercePos = (loc) => {
      if (loc instanceof Position) return loc;
      if (loc && typeof loc === 'object') {
        if (typeof loc.line === 'number') {
          return new Position(loc.line, loc.character || 0);
        }
        if (loc.start) {
          return coercePos(loc.start);
        }
      }
      return new Position(0, 0);
    };
    const coerceRng = (loc) => {
      if (loc instanceof Range) return loc;
      if (loc && typeof loc === 'object' && loc.start && loc.end) {
        return new Range(coercePos(loc.start), coercePos(loc.end));
      }
      const p = coercePos(loc);
      return new Range(p, p);
    };
    const pendingEdits = [];
    let pendingEol = undefined;
    const builder = {
      replace: (location, value) => {
        pendingEdits.push({ kind: 'replace', range: coerceRng(location), text: String(value ?? '') });
      },
      insert: (location, value) => {
        const pos = coercePos(location);
        pendingEdits.push({ kind: 'insert', range: new Range(pos, pos), text: String(value ?? '') });
      },
      delete: (location) => {
        pendingEdits.push({ kind: 'delete', range: coerceRng(location), text: '' });
      },
      setEndOfLine: (endOfLine) => {
        if (endOfLine === 1 || endOfLine === 2) {
          pendingEol = endOfLine;
        }
      },
    };
    callback(builder);
    if (pendingEdits.length === 0 && pendingEol === undefined) {
      return true;
    }
    let ok = true;
    if (pendingEdits.length > 0) {
      const wsEdit = new WorkspaceEdit();
      for (const item of pendingEdits) {
        wsEdit.replace(this.document.uri, item.range, item.text);
      }
      ok = await workspace.applyEdit(wsEdit);
    }
    if (pendingEol !== undefined) {
      this.document.eol = pendingEol;
      const eolRes = await rpc.call('window.setTextEditorEol', {
        editorId: this.id,
        uri: this.document.uri.toString(),
        eol: pendingEol,
        options: options || {},
      });
      if (eolRes === false) {
        ok = false;
      }
    }
    return ok;
  }

  async insertSnippet(snippet, location, options) {
    const value = snippet && typeof snippet.value === 'string' ? snippet.value : String(snippet ?? '');
    const target = location || this.selection;
    const locations = Array.isArray(target) ? target : [target];
    const rpcRes = await rpc.call('window.insertSnippet', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      snippet: value,
      locations,
      options: options || {},
    });
    if (typeof rpcRes === 'boolean') {
      return rpcRes;
    }
    return await this.edit((builder) => {
      for (const loc of locations) {
        builder.replace(loc, value);
      }
    });
  }

  setDecorations(decorationType, rangesOrOptions) {
    if (!decorationType || typeof decorationType.key !== 'string') {
      return;
    }
    const list = Array.isArray(rangesOrOptions) ? rangesOrOptions : [];
    const decorations = list.map((entry) => {
      if (entry instanceof Range || (entry && entry.start && entry.end && !entry.range)) {
        return { range: toRange(entry) };
      }
      if (entry && typeof entry === 'object' && entry.range) {
        const out = { range: toRange(entry.range) };
        if (entry.hoverMessage !== undefined) {
          if (Array.isArray(entry.hoverMessage)) {
            out.hoverMessage = entry.hoverMessage.map(serializeTooltip);
          } else {
            out.hoverMessage = serializeTooltip(entry.hoverMessage);
          }
        }
        if (entry.renderOptions && typeof entry.renderOptions === 'object') {
          out.renderOptions = serializeDecorationRenderOptions(entry.renderOptions);
        }
        return out;
      }
      return null;
    }).filter(Boolean);

    rpc.fireAndForget('window.setTextEditorDecorations', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      key: decorationType.key,
      decorations,
    });
  }

  revealRange(range, revealType = 0) {
    rpc.fireAndForget('window.revealTextEditorRange', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      range: toRange(range),
      revealType: typeof revealType === 'number' ? revealType : 0,
    });
  }

  show(column) {
    rpc.fireAndForget('window.showTextEditor', {
      editorId: this.id,
      uri: this.document.uri.toString(),
      viewColumn: typeof column === 'number' ? column : this.viewColumn,
    });
  }

  hide() {
    rpc.fireAndForget('window.hideTextEditor', {
      editorId: this.id,
      uri: this.document.uri.toString(),
    });
  }
}

let nextStatusBarId = 1;
let nextStatusBarMsgId = 1;
let nextOutputChannelId = 1;
let nextTerminalId = 1;
let nextPromptClientId = 1;
let nextQuickInputId = 1;
let nextProgressId = 1;
let nextDecorationTypeId = 1;
let nextWindowProviderId = 1;

let _activeTextEditor = undefined;
let _activeTextEditorFromSync = false;
let _visibleTextEditors = [];
let _activeNotebookEditor = undefined;
let _visibleNotebookEditors = [];
let _activeColorTheme = { kind: ColorThemeKind.Dark };
let _windowState = { focused: true, active: true };
let _activeTerminal = undefined;

const _onDidChangeActiveTextEditor = new EventEmitter();
const _onDidChangeVisibleTextEditors = new EventEmitter();
const _onDidChangeActiveColorTheme = new EventEmitter();
const _onDidChangeWindowState = new EventEmitter();
const _onDidOpenTerminal = new EventEmitter();
const _onDidCloseTerminal = new EventEmitter();
const _onDidChangeActiveTerminal = new EventEmitter();
const _onDidChangeTerminalState = new EventEmitter();
const _onDidWriteTerminalData = new EventEmitter();
const _onDidChangeTerminalShellIntegration = new EventEmitter();
const _onDidStartTerminalShellExecution = new EventEmitter();
const _onDidEndTerminalShellExecution = new EventEmitter();
const _onDidChangeActiveNotebookEditor = new EventEmitter();
const _onDidChangeVisibleNotebookEditors = new EventEmitter();
const _onDidChangeTabGroups = new EventEmitter();
const _onDidChangeTabs = new EventEmitter();

const _webviewViewProviders = new Map();
const _webviewViews = new Map();
const _treeDndControllers = new Map();
const _treeViews = new Map();
const _terminalProxies = new Map();
const _terminalPtys = new Map();
const _quickInputs = new Map();
const _progressCancelSources = new Map();

let _tabGroupsAll = [
  {
    isActive: true,
    viewColumn: 1,
    activeTab: undefined,
    tabs: [],
  },
];

function reviveTabInput(raw) {
  if (!raw || typeof raw !== 'object') return undefined;
  switch (raw.kind) {
    case 'text':
      return new TabInputText(raw.uri);
    case 'textDiff':
      return new TabInputTextDiff(raw.original, raw.modified);
    case 'custom':
      return new TabInputCustom(raw.uri, raw.viewType);
    case 'webview':
      return new TabInputWebview(raw.viewType);
    case 'notebook':
      return new TabInputNotebook(raw.uri, raw.notebookType);
    case 'notebookDiff':
      return new TabInputNotebookDiff(raw.original, raw.modified, raw.notebookType);
    case 'terminal':
      return new TabInputTerminal();
    default:
      if (raw.uri) return new TabInputText(raw.uri);
      return raw;
  }
}

function reviveTabGroup(rawGroup) {
  const group = {
    isActive: Boolean(rawGroup && rawGroup.isActive),
    viewColumn: typeof (rawGroup && rawGroup.viewColumn) === 'number' ? rawGroup.viewColumn : 1,
    activeTab: undefined,
    tabs: [],
  };
  const rawTabs = Array.isArray(rawGroup && rawGroup.tabs) ? rawGroup.tabs : [];
  group.tabs = rawTabs.map((t) => {
    const tab = {
      id: t.id,
      label: String(t.label ?? ''),
      group,
      input: reviveTabInput(t.input),
      isActive: Boolean(t.isActive),
      isDirty: Boolean(t.isDirty),
      isPinned: Boolean(t.isPinned),
      isPreview: Boolean(t.isPreview),
    };
    if (tab.isActive) {
      group.activeTab = tab;
    }
    return tab;
  });
  return group;
}

const tabGroups = {
  get all() {
    return _tabGroupsAll.slice();
  },
  get activeTabGroup() {
    return _tabGroupsAll.find((g) => g.isActive) || _tabGroupsAll[0] || {
      isActive: true,
      viewColumn: 1,
      activeTab: undefined,
      tabs: [],
    };
  },
  onDidChangeTabGroups: _onDidChangeTabGroups.event,
  onDidChangeTabs: _onDidChangeTabs.event,
  async close(tabOrTabs, preserveFocus = false) {
    const items = Array.isArray(tabOrTabs) ? tabOrTabs : [tabOrTabs];
    const serialized = items.filter(Boolean).map((item) => {
      if (Array.isArray(item.tabs)) {
        return { kind: 'group', viewColumn: item.viewColumn };
      }
      return {
        kind: 'tab',
        id: item.id,
        label: item.label,
        viewColumn: item.group && item.group.viewColumn,
        uri: item.input && item.input.uri ? item.input.uri.toString() : undefined,
      };
    });
    const res = await rpc.call('window.closeTabs', {
      targets: serialized,
      preserveFocus: Boolean(preserveFocus),
    });
    return res === null ? true : Boolean(res);
  },
};

function createQuickInputBase(kind) {
  const id = `qi_${kind}_${nextQuickInputId++}`;
  let _title = undefined;
  let _step = undefined;
  let _totalSteps = undefined;
  let _enabled = true;
  let _busy = false;
  let _ignoreFocusOut = false;
  let _buttons = [];
  let _value = '';
  let _placeholder = undefined;
  let _visible = false;
  let _disposed = false;

  const _onDidChangeValue = new EventEmitter();
  const _onDidAccept = new EventEmitter();
  const _onDidTriggerButton = new EventEmitter();
  const _onDidHide = new EventEmitter();

  const extraState = kind === 'quickPick'
    ? {
        items: [],
        canSelectMany: false,
        matchOnDescription: false,
        matchOnDetail: false,
        keepScrollPosition: false,
        activeItems: [],
        selectedItems: [],
        onDidChangeSelection: new EventEmitter(),
        onDidChangeActive: new EventEmitter(),
        onDidTriggerItemButton: new EventEmitter(),
      }
    : {
        password: false,
        prompt: undefined,
        validationMessage: undefined,
        valueSelection: undefined,
      };

  const serializeState = () => {
    const base = {
      id,
      kind,
      title: _title,
      step: _step,
      totalSteps: _totalSteps,
      enabled: _enabled,
      busy: _busy,
      ignoreFocusOut: _ignoreFocusOut,
      buttons: serializeQuickInputButtons(_buttons),
      value: _value,
      placeholder: _placeholder,
    };
    if (kind === 'quickPick') {
      base.items = extraState.items.map(serializeQuickPickItem);
      base.canSelectMany = extraState.canSelectMany;
      base.matchOnDescription = extraState.matchOnDescription;
      base.matchOnDetail = extraState.matchOnDetail;
      base.keepScrollPosition = extraState.keepScrollPosition;
      base.activeItems = extraState.activeItems.map(serializeQuickPickItem);
      base.selectedItems = extraState.selectedItems.map(serializeQuickPickItem);
    } else {
      base.password = extraState.password;
      base.prompt = extraState.prompt;
      base.validationMessage = extraState.validationMessage;
      base.valueSelection = extraState.valueSelection;
    }
    return base;
  };

  const sync = () => {
    if (_disposed) return;
    rpc.fireAndForget('window.updateQuickInput', serializeState());
  };

  rpc.fireAndForget('window.createQuickInput', serializeState());

  const input = {
    _id: id,
    get title() { return _title; },
    set title(v) { _title = v; sync(); },
    get step() { return _step; },
    set step(v) { _step = v; sync(); },
    get totalSteps() { return _totalSteps; },
    set totalSteps(v) { _totalSteps = v; sync(); },
    get enabled() { return _enabled; },
    set enabled(v) { _enabled = Boolean(v); sync(); },
    get busy() { return _busy; },
    set busy(v) { _busy = Boolean(v); sync(); },
    get ignoreFocusOut() { return _ignoreFocusOut; },
    set ignoreFocusOut(v) { _ignoreFocusOut = Boolean(v); sync(); },
    get buttons() { return _buttons; },
    set buttons(v) { _buttons = Array.isArray(v) ? v.slice() : []; sync(); },
    get value() { return _value; },
    set value(v) { _value = String(v ?? ''); sync(); },
    get placeholder() { return _placeholder; },
    set placeholder(v) { _placeholder = v; sync(); },
    onDidChangeValue: _onDidChangeValue.event,
    onDidAccept: _onDidAccept.event,
    onDidTriggerButton: _onDidTriggerButton.event,
    onDidHide: _onDidHide.event,
    show() {
      if (_disposed) return;
      _visible = true;
      rpc.fireAndForget('window.showQuickInput', serializeState());
    },
    hide() {
      if (_disposed || !_visible) return;
      _visible = false;
      rpc.fireAndForget('window.hideQuickInput', { id });
      _onDidHide.fire();
    },
    dispose() {
      if (_disposed) return;
      const wasVisible = _visible;
      _disposed = true;
      _visible = false;
      _quickInputs.delete(id);
      rpc.fireAndForget('window.disposeQuickInput', { id });
      if (wasVisible) {
        _onDidHide.fire();
      }
      _onDidChangeValue.dispose();
      _onDidAccept.dispose();
      _onDidTriggerButton.dispose();
      _onDidHide.dispose();
      if (kind === 'quickPick') {
        extraState.onDidChangeSelection.dispose();
        extraState.onDidChangeActive.dispose();
        extraState.onDidTriggerItemButton.dispose();
      }
    },
    _handleHostEvent(payload) {
      if (_disposed || !payload) return;
      switch (payload.event) {
        case 'didChangeValue':
          _value = String(payload.value ?? '');
          _onDidChangeValue.fire(_value);
          break;
        case 'didAccept':
          if (payload.value !== undefined) _value = String(payload.value ?? '');
          if (kind === 'quickPick' && Array.isArray(payload.selectedItems)) {
            extraState.selectedItems = payload.selectedItems.map(resolveQuickPickItemMatch);
          }
          _onDidAccept.fire();
          break;
        case 'didHide':
          if (_visible) {
            _visible = false;
            _onDidHide.fire();
          }
          break;
        case 'didTriggerButton': {
          const btn = typeof payload.buttonIndex === 'number'
            ? _buttons[payload.buttonIndex]
            : (payload.button || _buttons[0]);
          if (btn) _onDidTriggerButton.fire(btn);
          break;
        }
        case 'didChangeSelection':
          if (kind === 'quickPick') {
            const rawSel = Array.isArray(payload.items) ? payload.items : (Array.isArray(payload.selectedItems) ? payload.selectedItems : []);
            extraState.selectedItems = rawSel.map(resolveQuickPickItemMatch);
            extraState.onDidChangeSelection.fire(extraState.selectedItems);
          }
          break;
        case 'didChangeActive':
          if (kind === 'quickPick') {
            const rawAct = Array.isArray(payload.items) ? payload.items : (Array.isArray(payload.activeItems) ? payload.activeItems : []);
            extraState.activeItems = rawAct.map(resolveQuickPickItemMatch);
            extraState.onDidChangeActive.fire(extraState.activeItems);
          }
          break;
        case 'didTriggerItemButton':
          if (kind === 'quickPick') {
            const matchedItem = resolveQuickPickItemMatch(payload.item);
            const itemButtons = (matchedItem && Array.isArray(matchedItem.buttons)) ? matchedItem.buttons : [];
            const btn = typeof payload.buttonIndex === 'number'
              ? itemButtons[payload.buttonIndex]
              : (payload.button || itemButtons[0]);
            extraState.onDidTriggerItemButton.fire({ item: matchedItem, button: btn });
          }
          break;
        default:
          break;
      }
    },
  };

  function resolveQuickPickItemMatch(rawItem) {
    if (!rawItem || kind !== 'quickPick') return rawItem;
    if (typeof rawItem === 'number' && extraState.items[rawItem]) {
      return extraState.items[rawItem];
    }
    const label = typeof rawItem === 'string' ? rawItem : rawItem.label;
    const found = extraState.items.find((it) => it && it.label === label && it.kind !== QuickPickItemKind.Separator);
    return found || rawItem;
  }

  if (kind === 'quickPick') {
    Object.defineProperties(input, {
      items: {
        get() { return extraState.items; },
        set(v) { extraState.items = Array.isArray(v) ? v.slice() : []; sync(); },
        enumerable: true,
      },
      canSelectMany: {
        get() { return extraState.canSelectMany; },
        set(v) { extraState.canSelectMany = Boolean(v); sync(); },
        enumerable: true,
      },
      canPickMany: {
        get() { return extraState.canSelectMany; },
        set(v) { extraState.canSelectMany = Boolean(v); sync(); },
        enumerable: false,
      },
      matchOnDescription: {
        get() { return extraState.matchOnDescription; },
        set(v) { extraState.matchOnDescription = Boolean(v); sync(); },
        enumerable: true,
      },
      matchOnDetail: {
        get() { return extraState.matchOnDetail; },
        set(v) { extraState.matchOnDetail = Boolean(v); sync(); },
        enumerable: true,
      },
      keepScrollPosition: {
        get() { return extraState.keepScrollPosition; },
        set(v) { extraState.keepScrollPosition = Boolean(v); sync(); },
        enumerable: true,
      },
      activeItems: {
        get() { return extraState.activeItems; },
        set(v) { extraState.activeItems = Array.isArray(v) ? v.slice() : []; sync(); },
        enumerable: true,
      },
      selectedItems: {
        get() { return extraState.selectedItems; },
        set(v) { extraState.selectedItems = Array.isArray(v) ? v.slice() : []; sync(); },
        enumerable: true,
      },
      onDidChangeSelection: {
        value: extraState.onDidChangeSelection.event,
        enumerable: true,
      },
      onDidChangeActive: {
        value: extraState.onDidChangeActive.event,
        enumerable: true,
      },
      onDidTriggerItemButton: {
        value: extraState.onDidTriggerItemButton.event,
        enumerable: true,
      },
    });
  } else {
    Object.defineProperties(input, {
      password: {
        get() { return extraState.password; },
        set(v) { extraState.password = Boolean(v); sync(); },
        enumerable: true,
      },
      prompt: {
        get() { return extraState.prompt; },
        set(v) { extraState.prompt = v; sync(); },
        enumerable: true,
      },
      validationMessage: {
        get() { return extraState.validationMessage; },
        set(v) { extraState.validationMessage = v; sync(); },
        enumerable: true,
      },
      valueSelection: {
        get() { return extraState.valueSelection; },
        set(v) { extraState.valueSelection = v; sync(); },
        enumerable: true,
      },
    });
  }

  _quickInputs.set(id, input);
  return input;
}

function wrapTextEditor(raw) {
  if (!raw || typeof raw !== 'object' || !raw.document) {
    return undefined;
  }
  return new TextEditorProxy(raw);
}

function normalizeSerialOptions(options) {
  if (!options || typeof options !== 'object') {
    return {};
  }
  const clean = {};
  for (const key of Object.keys(options)) {
    const val = options[key];
    if (typeof val !== 'function' && val !== undefined) {
      clean[key] = val;
    }
  }
  return clean;
}

const window = {
  get activeTextEditor() {
    if (rpc.hasSyncTransport()) {
      const raw = rpc.callSync('window.getActiveTextEditor');
      if (raw === null) {
        if (_activeTextEditorFromSync) {
          _activeTextEditor = undefined;
          _activeTextEditorFromSync = false;
        }
      } else if (raw !== undefined) {
        _activeTextEditor = wrapTextEditor(raw);
        _activeTextEditorFromSync = Boolean(_activeTextEditor);
      }
    }
    return _activeTextEditor;
  },

  get visibleTextEditors() {
    if (rpc.hasSyncTransport()) {
      const raw = rpc.callSync('window.getVisibleTextEditors');
      if (Array.isArray(raw)) {
        _visibleTextEditors = raw.map(wrapTextEditor).filter(Boolean);
      }
    }
    return _visibleTextEditors.slice();
  },

  get activeNotebookEditor() {
    return _activeNotebookEditor;
  },

  get visibleNotebookEditors() {
    return _visibleNotebookEditors.slice();
  },

  get terminals() {
    return Array.from(_terminalProxies.values());
  },

  get activeTerminal() {
    return _activeTerminal;
  },

  get activeColorTheme() {
    return { ..._activeColorTheme };
  },

  get state() {
    return { ..._windowState };
  },

  tabGroups,

  async showTextDocument(documentOrUri, columnOrOptions, preserveFocus) {
    let uriStr = '';
    if (typeof documentOrUri === 'string') {
      uriStr = workspace._uriFromInput(documentOrUri).toString();
    } else if (documentOrUri && documentOrUri.uri) {
      uriStr = documentOrUri.uri.toString();
    } else if (documentOrUri && typeof documentOrUri.toString === 'function') {
      uriStr = documentOrUri.toString();
    }

    let viewColumn = undefined;
    let resolvedPreserveFocus = Boolean(preserveFocus);
    let options = {};
    if (typeof columnOrOptions === 'number') {
      viewColumn = columnOrOptions;
    } else if (columnOrOptions && typeof columnOrOptions === 'object') {
      options = columnOrOptions;
      if (typeof columnOrOptions.viewColumn === 'number') {
        viewColumn = columnOrOptions.viewColumn;
      }
      if (columnOrOptions.preserveFocus !== undefined) {
        resolvedPreserveFocus = Boolean(columnOrOptions.preserveFocus);
      }
    }

    const res = await rpc.call('window.showTextDocument', {
      uri: uriStr,
      viewColumn,
      preserveFocus: resolvedPreserveFocus,
      options,
    });
    const editor = wrapTextEditor(res);
    if (editor) {
      if (!resolvedPreserveFocus || !_activeTextEditor) {
        _activeTextEditor = editor;
        _activeTextEditorFromSync = false;
      }
      if (!_visibleTextEditors.some((e) => e.document.uri.toString() === editor.document.uri.toString())) {
        _visibleTextEditors.push(editor);
      }
      return editor;
    }
    return undefined;
  },

  // Messages
  async showInformationMessage(message, ...items) {
    const res = await rpc.call('window.showInformationMessage', { message, items });
    return res === null || res === undefined ? undefined : res;
  },

  async showWarningMessage(message, ...items) {
    const res = await rpc.call('window.showWarningMessage', { message, items });
    return res === null || res === undefined ? undefined : res;
  },

  async showErrorMessage(message, ...items) {
    const res = await rpc.call('window.showErrorMessage', { message, items });
    return res === null || res === undefined ? undefined : res;
  },

  // Progress
  async withProgress(options, task) {
    if (typeof task !== 'function') {
      throw new Error('withProgress requires a task function');
    }
    const id = `progress_${nextProgressId++}`;
    const opts = options && typeof options === 'object' ? options : { location: 15 };
    const location = typeof opts.location === 'number'
      ? opts.location
      : (opts.location && typeof opts.location === 'object' ? opts.location : 15);
    const title = opts.title !== undefined ? String(opts.title) : undefined;
    const cancellable = Boolean(opts.cancellable);

    const cts = new CancellationTokenSource();
    _progressCancelSources.set(id, cts);

    rpc.fireAndForget('window.startProgress', {
      id,
      location,
      title,
      cancellable,
    });

    const progress = {
      report(value) {
        if (!value || typeof value !== 'object') return;
        rpc.fireAndForget('window.reportProgress', {
          id,
          message: value.message !== undefined ? String(value.message) : undefined,
          increment: typeof value.increment === 'number' ? value.increment : undefined,
        });
      },
    };

    try {
      return await task(progress, cts.token);
    } finally {
      _progressCancelSources.delete(id);
      rpc.fireAndForget('window.endProgress', { id });
    }
  },

  // Dialogs & Workspace Folder Pick
  async showOpenDialog(options = {}) {
    const res = await rpc.call('window.showOpenDialog', {
      options: serializeDialogOptions(options),
    });
    if (!Array.isArray(res) || res.length === 0) {
      return undefined;
    }
    return res.map((u) => workspace._uriFromInput(u));
  },

  async showSaveDialog(options = {}) {
    const res = await rpc.call('window.showSaveDialog', {
      options: serializeDialogOptions(options),
    });
    if (!res) {
      return undefined;
    }
    return workspace._uriFromInput(res);
  },

  async showWorkspaceFolderPick(options = {}) {
    const folders = workspace.workspaceFolders || [];
    const res = await rpc.call('window.showWorkspaceFolderPick', {
      options: normalizeSerialOptions(options),
      folders: folders.map((f) => ({ name: f.name, uri: f.uri.toString(), index: f.index })),
    });
    if (!res) {
      return undefined;
    }
    if (typeof res === 'string') {
      const match = folders.find((f) => f.uri.toString() === res || f.name === res);
      if (match) return match;
    }
    if (typeof res === 'object') {
      const targetUri = res.uri ? workspace._uriFromInput(res.uri) : undefined;
      if (targetUri) {
        const match = folders.find((f) => f.uri.toString() === targetUri.toString());
        if (match) return match;
        return {
          uri: targetUri,
          name: res.name || targetUri.fsPath,
          index: typeof res.index === 'number' ? res.index : 0,
        };
      }
    }
    return undefined;
  },

  // Quick Pick & Input
  createQuickPick() {
    return createQuickInputBase('quickPick');
  },

  createInputBox() {
    return createQuickInputBase('inputBox');
  },

  async showQuickPick(items, options = {}, token) {
    if (token && token.isCancellationRequested) {
      return undefined;
    }
    const rawItems = Array.isArray(items) ? items : await Promise.resolve(items);
    if (token && token.isCancellationRequested) {
      return undefined;
    }
    const list = Array.isArray(rawItems) ? rawItems : [];
    const allStrings = list.length > 0 && list.every(i => typeof i === 'string');
    const normalized = list.map(i => (typeof i === 'string' ? { label: i } : i));
    const clientId = `prompt_qp_${nextPromptClientId++}`;
    const hasOnDidSelectItem = Boolean(options && typeof options.onDidSelectItem === 'function');

    let selectSub = null;
    if (hasOnDidSelectItem) {
      const onSelectEvent = rpc.createEvent('window.quickPickDidSelectItem');
      selectSub = onSelectEvent((payload) => {
        if (!payload || payload.clientId !== clientId) return;
        const rawItem = payload.item;
        const mapped = allStrings && rawItem && typeof rawItem === 'object' && typeof rawItem.label === 'string'
          ? rawItem.label
          : rawItem;
        options.onDidSelectItem(mapped);
      });
    }

    let tokenSub = null;
    let cancelResolve = null;
    const cancelPromise = token
      ? new Promise((resolve) => {
          cancelResolve = resolve;
          tokenSub = token.onCancellationRequested(() => {
            rpc.fireAndForget('window.cancelPrompt', { clientId });
            resolve(undefined);
          });
        })
      : null;

    try {
      const rpcPromise = rpc.call('window.showQuickPick', {
        items: normalized,
        options: normalizeSerialOptions(options),
        clientId,
        hasOnDidSelectItem,
      });
      if (cancelPromise) {
        rpcPromise.catch(() => {});
      }
      const res = cancelPromise
        ? await Promise.race([rpcPromise, cancelPromise])
        : await rpcPromise;
      if ((token && token.isCancellationRequested) || res === null || res === undefined) {
        return undefined;
      }
      if (allStrings) {
        if (options && options.canPickMany && Array.isArray(res)) {
          return res.map(item => (item && typeof item === 'object' && typeof item.label === 'string' ? item.label : item));
        }
        if (res && typeof res === 'object' && typeof res.label === 'string') {
          return res.label;
        }
      }
      return res;
    } finally {
      if (cancelResolve) cancelResolve = null;
      if (tokenSub && typeof tokenSub.dispose === 'function') tokenSub.dispose();
      if (selectSub && typeof selectSub.dispose === 'function') selectSub.dispose();
    }
  },

  async showInputBox(options = {}, token) {
    if (token && token.isCancellationRequested) {
      return undefined;
    }
    const clientId = `prompt_ib_${nextPromptClientId++}`;
    const hasValidateInput = Boolean(options && typeof options.validateInput === 'function');
    if (hasValidateInput && typeof rpc.registerInputValidator === 'function') {
      rpc.registerInputValidator(clientId, options.validateInput);
    }

    let tokenSub = null;
    const cancelPromise = token
      ? new Promise((resolve) => {
          tokenSub = token.onCancellationRequested(() => {
            rpc.fireAndForget('window.cancelPrompt', { clientId });
            resolve(undefined);
          });
        })
      : null;

    try {
      const rpcPromise = rpc.call('window.showInputBox', {
        options: normalizeSerialOptions(options),
        clientId,
        hasValidateInput,
      });
      if (cancelPromise) {
        rpcPromise.catch(() => {});
      }
      const res = cancelPromise
        ? await Promise.race([rpcPromise, cancelPromise])
        : await rpcPromise;
      if ((token && token.isCancellationRequested) || res === null || res === undefined) {
        return undefined;
      }
      if (hasValidateInput && typeof options.validateInput === 'function') {
        const validationResult = await options.validateInput(res);
        const invalidMsg = typeof validationResult === 'string'
          ? validationResult
          : (validationResult && typeof validationResult === 'object' && typeof validationResult.message === 'string'
              ? validationResult.message
              : '');
        if (invalidMsg) {
          return undefined;
        }
      }
      return res;
    } finally {
      if (hasValidateInput && typeof rpc.unregisterInputValidator === 'function') {
        rpc.unregisterInputValidator(clientId);
      }
      if (tokenSub && typeof tokenSub.dispose === 'function') tokenSub.dispose();
    }
  },

  // Text Editor Decorations
  createTextEditorDecorationType(options = {}) {
    const key = `dec_type_${nextDecorationTypeId++}`;
    const serialized = serializeDecorationRenderOptions(options);
    rpc.fireAndForget('window.createTextEditorDecorationType', {
      key,
      options: serialized,
    });
    let disposed = false;
    return {
      key,
      dispose() {
        if (disposed) return;
        disposed = true;
        rpc.fireAndForget('window.disposeTextEditorDecorationType', { key });
      },
    };
  },

  // Status Bar
  createStatusBarItem(idOrAlignment, alignmentOrPriority, priority) {
    let id;
    let alignment;
    let prio;
    if (typeof idOrAlignment === 'string') {
      id = idOrAlignment;
      alignment = typeof alignmentOrPriority === 'number' ? alignmentOrPriority : StatusBarAlignment.Left;
      prio = typeof priority === 'number' ? priority : 0;
    } else {
      id = `sb_item_${nextStatusBarId++}`;
      alignment = typeof idOrAlignment === 'number' ? idOrAlignment : StatusBarAlignment.Left;
      prio = typeof alignmentOrPriority === 'number' ? alignmentOrPriority : 0;
    }
    return new StatusBarItemProxy(id, alignment, prio);
  },

  setStatusBarMessage(text, hideAfterTimeoutOrThenable) {
    const id = `sb_msg_${nextStatusBarMsgId++}`;
    rpc.fireAndForget('window.setStatusBarMessage', {
      id,
      text: String(text ?? ''),
    });
    let disposed = false;
    let timer = null;
    const disposable = new Disposable(() => {
      if (disposed) return;
      disposed = true;
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      rpc.fireAndForget('window.clearStatusBarMessage', { id });
    });

    if (typeof hideAfterTimeoutOrThenable === 'number' && Number.isFinite(hideAfterTimeoutOrThenable)) {
      timer = setTimeout(() => {
        disposable.dispose();
      }, Math.max(0, hideAfterTimeoutOrThenable));
      if (timer && typeof timer.unref === 'function') {
        timer.unref();
      }
    } else if (hideAfterTimeoutOrThenable && typeof hideAfterTimeoutOrThenable.then === 'function') {
      Promise.resolve(hideAfterTimeoutOrThenable).then(
        () => disposable.dispose(),
        () => disposable.dispose()
      );
    }
    return disposable;
  },

  // Tree Data Provider
  registerTreeDataProvider(viewId, provider) {
    const proxyDisp = rpc.registerObjectProxy('TreeDataProvider', viewId, provider, [
      'getTreeItem',
      'getChildren',
      'getParent',
      'resolveTreeItem',
    ]);
    let changeSub = null;
    if (provider && typeof provider.onDidChangeTreeData === 'function') {
      changeSub = provider.onDidChangeTreeData((elementOrElements) => {
        const elementIds = [];
        if (Array.isArray(elementOrElements)) {
          for (const el of elementOrElements) {
            const handle = typeof rpc.resolveTreeElementHandle === 'function'
              ? rpc.resolveTreeElementHandle(viewId, el)
              : null;
            if (handle) elementIds.push(handle);
          }
        } else if (elementOrElements !== undefined && elementOrElements !== null) {
          const handle = typeof rpc.resolveTreeElementHandle === 'function'
            ? rpc.resolveTreeElementHandle(viewId, elementOrElements)
            : null;
          if (handle) elementIds.push(handle);
        }
        rpc.fireAndForget('treeView.onDidChangeTreeData', {
          providerId: viewId,
          elementIds,
        });
      });
    }
    return new Disposable(() => {
      if (changeSub && typeof changeSub.dispose === 'function') {
        changeSub.dispose();
      }
      proxyDisp.dispose();
    });
  },

  createTreeView(viewId, options = {}) {
    const providerDisposable = options && options.treeDataProvider
      ? this.registerTreeDataProvider(viewId, options.treeDataProvider)
      : new Disposable(() => {});
    const selectionEmitter = new EventEmitter();
    const visibilityEmitter = new EventEmitter();
    const checkboxEmitter = new EventEmitter();

    let _title = undefined;
    let _description = undefined;
    let _message = undefined;
    let _badge = undefined;
    let _visible = true;
    let _selection = [];

    const syncMeta = () => {
      rpc.fireAndForget('treeView.updateMeta', {
        viewId,
        title: _title,
        description: _description,
        message: _message,
        badge: _badge,
      });
    };

    if (options && options.dragAndDropController) {
      _treeDndControllers.set(viewId, options.dragAndDropController);
    }
    const dnd = options && options.dragAndDropController;
    rpc.fireAndForget('treeView.setOptions', {
      viewId,
      showCollapseAll: Boolean(options && options.showCollapseAll),
      canSelectMany: Boolean(options && options.canSelectMany),
      dragMimeTypes: dnd && Array.isArray(dnd.dragMimeTypes) ? dnd.dragMimeTypes : [],
      dropMimeTypes: dnd && Array.isArray(dnd.dropMimeTypes) ? dnd.dropMimeTypes : [],
      manageCheckboxStateManually: Boolean(options && options.manageCheckboxStateManually),
    });

    const mapHandle = (h) => {
      if (typeof h === 'string' && typeof rpc.lookupTreeElementByHandle === 'function') {
        const found = rpc.lookupTreeElementByHandle(viewId, h);
        return found !== undefined ? found : h;
      }
      return h;
    };

    const selSub = rpc.createEvent(`treeView.onDidChangeSelection.${viewId}`)((payload) => {
      const rawIds = Array.isArray(payload) ? payload : (payload && Array.isArray(payload.selection) ? payload.selection : []);
      _selection = rawIds.map(mapHandle);
      selectionEmitter.fire({ selection: _selection.slice() });
    });

    const visSub = rpc.createEvent(`treeView.onDidChangeVisibility.${viewId}`)((payload) => {
      const next = typeof payload === 'boolean' ? payload : Boolean(payload && payload.visible);
      _visible = next;
      visibilityEmitter.fire({ visible: _visible });
    });

    const cbSub = rpc.createEvent(`treeView.onDidChangeCheckboxState.${viewId}`)((payload) => {
      const rawItems = Array.isArray(payload) ? payload : (payload && Array.isArray(payload.items) ? payload.items : []);
      const mapped = rawItems.map((entry) => {
        if (Array.isArray(entry)) {
          return [mapHandle(entry[0]), entry[1]];
        }
        return [mapHandle(entry && entry.elementId), entry && entry.state];
      });
      checkboxEmitter.fire({ items: mapped });
    });

    const view = {
      viewId,
      get visible() { return _visible; },
      get selection() { return _selection.slice(); },
      get title() { return _title; },
      set title(v) { _title = v; syncMeta(); },
      get description() { return _description; },
      set description(v) { _description = v; syncMeta(); },
      get message() { return _message; },
      set message(v) { _message = v; syncMeta(); },
      get badge() { return _badge; },
      set badge(v) { _badge = v; syncMeta(); },
      onDidExpandElement: rpc.createEvent(`treeView.onDidExpandElement.${viewId}`),
      onDidCollapseElement: rpc.createEvent(`treeView.onDidCollapseElement.${viewId}`),
      onDidChangeSelection: selectionEmitter.event,
      onDidChangeVisibility: visibilityEmitter.event,
      onDidChangeCheckboxState: checkboxEmitter.event,
      async reveal(element, revealOptions = {}) {
        const elementId = typeof rpc.resolveTreeElementHandle === 'function'
          ? rpc.resolveTreeElementHandle(viewId, element)
          : (element && element.id ? element.id : null);
        await rpc.call('treeView.reveal', {
          viewId,
          elementId,
          options: {
            select: revealOptions.select !== false,
            focus: Boolean(revealOptions.focus),
            expand: revealOptions.expand,
          },
        });
      },
      dispose() {
        _treeViews.delete(viewId);
        _treeDndControllers.delete(viewId);
        selSub.dispose();
        visSub.dispose();
        cbSub.dispose();
        selectionEmitter.dispose();
        visibilityEmitter.dispose();
        checkboxEmitter.dispose();
        providerDisposable.dispose();
      },
    };
    _treeViews.set(viewId, view);
    return view;
  },

  // Output Channel
  createOutputChannel(name, languageIdOrOptions) {
    const channelName = name ? String(name) : 'Output';
    let languageId = null;
    let log = false;
    if (typeof languageIdOrOptions === 'string') {
      languageId = languageIdOrOptions;
    } else if (languageIdOrOptions && typeof languageIdOrOptions === 'object') {
      languageId = languageIdOrOptions.languageId || null;
      log = Boolean(languageIdOrOptions.log);
    }
    const id = `output_${nextOutputChannelId++}`;
    rpc.fireAndForget('window.createOutputChannel', {
      id,
      name: channelName,
      languageId,
      log,
    });
    return new OutputChannelProxy(id, channelName, languageId, log);
  },

  // Terminal (TerminalOptions, ExtensionTerminalOptions with Pseudoterminal, or (name, shellPath, shellArgs))
  createTerminal(nameOrOptions, shellPath, shellArgs) {
    let options;
    if (typeof nameOrOptions === 'string' || nameOrOptions === undefined) {
      options = {
        name: nameOrOptions,
        ...(shellPath !== undefined ? { shellPath } : {}),
        ...(shellArgs !== undefined ? { shellArgs } : {}),
      };
    } else {
      options = nameOrOptions || {};
    }

    const id = `term_${Date.now()}_${nextTerminalId++}`;
    const pty = options && typeof options.pty === 'object' && options.pty !== null ? options.pty : null;

    const serialOpts = normalizeSerialOptions({
      ...options,
      pty: undefined,
      cwd: options.cwd ? (typeof options.cwd === 'string' ? options.cwd : options.cwd.fsPath || options.cwd.toString()) : undefined,
      iconPath: serializeIconPath(options.iconPath),
      color: serializeColorOrThemeColor(options.color),
      isExtensionTerminal: Boolean(pty),
    });

    rpc.fireAndForget('window.createTerminal', { id, ...serialOpts });

    const ptyDisposables = [];
    let _name = options.name || 'Terminal';
    let _exitStatus = undefined;
    let _state = { isInteractedWith: false, shell: undefined };

    const shellIntegration = {
      cwd: options.cwd ? (typeof options.cwd === 'string' ? workspace._uriFromInput(options.cwd) : options.cwd) : undefined,
      async executeCommand(commandLine, args) {
        const cmdText = Array.isArray(args) && args.length > 0
          ? `${commandLine} ${args.join(' ')}`
          : String(commandLine || '');
        const execution = {
          commandLine: { value: cmdText, isTrusted: true, confidence: 2 },
          cwd: shellIntegration.cwd,
          read() {
            async function* gen() {
              const res = await rpc.call('window.executeTerminalCommand', {
                id,
                commandLine: cmdText,
              });
              if (res && typeof res.output === 'string' && res.output) {
                yield res.output;
              }
            }
            return gen();
          },
        };
        const res = await rpc.call('window.executeTerminalCommand', { id, commandLine: cmdText });
        _onDidStartTerminalShellExecution.fire({ terminal: proxy, execution });
        _onDidEndTerminalShellExecution.fire({ terminal: proxy, execution, exitCode: res ? res.exitCode : 0 });
        return execution;
      },
    };

    const proxy = {
      id,
      get name() { return _name; },
      creationOptions: options,
      get exitStatus() { return _exitStatus; },
      get state() { return _state; },
      get processId() {
        return rpc.call('window.getTerminalProcessId', { id }).then((res) =>
          typeof res === 'number' ? res : undefined
        );
      },
      shellIntegration,
      show(preserveFocus = false) {
        rpc.fireAndForget('window.showTerminal', { id, preserveFocus: Boolean(preserveFocus) });
      },
      hide() {
        rpc.fireAndForget('window.hideTerminal', { id });
      },
      sendText(text, addNewLine = true) {
        const payload = String(text ?? '');
        if (pty && typeof pty.handleInput === 'function') {
          pty.handleInput(addNewLine ? `${payload}\r` : payload);
        }
        rpc.fireAndForget('window.sendTerminalText', { id, text: payload, addNewLine });
      },
      dispose() {
        if (!_terminalProxies.has(id)) return;
        _terminalProxies.delete(id);
        _terminalPtys.delete(id);
        for (const d of ptyDisposables.splice(0)) {
          if (d && typeof d.dispose === 'function') d.dispose();
        }
        if (pty && typeof pty.close === 'function') {
          try {
            pty.close();
          } catch (_) {}
        }
        if (_activeTerminal === proxy) {
          const remaining = Array.from(_terminalProxies.values());
          _activeTerminal = remaining.length > 0 ? remaining[remaining.length - 1] : undefined;
          _onDidChangeActiveTerminal.fire(_activeTerminal);
        }
        rpc.fireAndForget('window.disposeTerminal', { id });
        _onDidCloseTerminal.fire(proxy);
      },
      _setExitStatus(st) { _exitStatus = st; },
      _setState(st) { _state = { ..._state, ...st }; },
    };

    if (pty) {
      _terminalPtys.set(id, { pty, proxy });
      if (typeof pty.onDidWrite === 'function') {
        ptyDisposables.push(pty.onDidWrite((data) => {
          const chunk = String(data ?? '');
          rpc.fireAndForget('window.writeTerminalPty', { id, data: chunk });
          _onDidWriteTerminalData.fire({ terminal: proxy, data: chunk });
        }));
      }
      if (typeof pty.onDidClose === 'function') {
        ptyDisposables.push(pty.onDidClose((exitCode) => {
          const code = typeof exitCode === 'number' ? exitCode : 0;
          _exitStatus = { code, reason: 2 };
          rpc.fireAndForget('window.closeTerminalPty', { id, exitCode: code });
          proxy.dispose();
        }));
      }
      if (typeof pty.onDidOverrideDimensions === 'function') {
        ptyDisposables.push(pty.onDidOverrideDimensions((dimensions) => {
          rpc.fireAndForget('window.overrideTerminalPtyDimensions', { id, dimensions });
        }));
      }
      if (typeof pty.onDidChangeName === 'function') {
        ptyDisposables.push(pty.onDidChangeName((nextName) => {
          _name = String(nextName ?? '');
          rpc.fireAndForget('window.changeTerminalPtyName', { id, name: _name });
        }));
      }
      if (typeof pty.open === 'function') {
        Promise.resolve().then(() => {
          if (_terminalPtys.has(id)) {
            try {
              pty.open({ columns: 80, rows: 24 });
            } catch (_) {}
          }
        });
      }
    }

    _terminalProxies.set(id, proxy);
    _activeTerminal = proxy;
    _onDidOpenTerminal.fire(proxy);
    _onDidChangeActiveTerminal.fire(proxy);
    return proxy;
  },

  // Window Providers
  registerUriHandler(handler) {
    if (!handler || typeof handler.handleUri !== 'function') {
      throw new Error('registerUriHandler requires handler.handleUri()');
    }
    const id = `uri_handler_${nextWindowProviderId++}`;
    const proxyDisp = rpc.registerObjectProxy('UriHandler', id, handler, ['handleUri'], { selector: id });
    rpc.fireAndForget('window.registerUriHandler', { id });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('window.unregisterUriHandler', { id });
    });
  },

  registerTerminalLinkProvider(provider) {
    if (!provider || typeof provider.provideTerminalLinks !== 'function') {
      throw new Error('registerTerminalLinkProvider requires provideTerminalLinks()');
    }
    const id = `term_link_${nextWindowProviderId++}`;
    const proxyDisp = rpc.registerObjectProxy(
      'TerminalLinkProvider',
      id,
      provider,
      ['provideTerminalLinks', 'handleTerminalLink'],
      { selector: id }
    );
    rpc.fireAndForget('window.registerTerminalLinkProvider', { id });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('window.unregisterTerminalLinkProvider', { id });
    });
  },

  registerTerminalProfileProvider(id, provider) {
    if (typeof id !== 'string' || !id.trim()) {
      throw new Error('registerTerminalProfileProvider requires a non-empty id');
    }
    if (!provider || typeof provider.provideTerminalProfile !== 'function') {
      throw new Error('registerTerminalProfileProvider requires provideTerminalProfile()');
    }
    const proxyDisp = rpc.registerObjectProxy(
      'TerminalProfileProvider',
      id,
      provider,
      ['provideTerminalProfile'],
      { selector: id }
    );
    rpc.fireAndForget('window.registerTerminalProfileProvider', { id });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('window.unregisterTerminalProfileProvider', { id });
    });
  },

  registerFileDecorationProvider(provider) {
    if (!provider || typeof provider.provideFileDecoration !== 'function') {
      throw new Error('registerFileDecorationProvider requires provideFileDecoration()');
    }
    const id = `file_dec_${nextWindowProviderId++}`;
    const proxyDisp = rpc.registerObjectProxy(
      'FileDecorationProvider',
      id,
      provider,
      ['provideFileDecoration'],
      { selector: id }
    );
    let changeSub = null;
    if (typeof provider.onDidChangeFileDecorations === 'function') {
      changeSub = provider.onDidChangeFileDecorations((uris) => {
        const list = uris === undefined
          ? null
          : (Array.isArray(uris) ? uris : [uris]).map((u) => workspace._uriFromInput(u).toString());
        rpc.fireAndForget('window.onDidChangeFileDecorations', { providerId: id, uris: list });
      });
    }
    rpc.fireAndForget('window.registerFileDecorationProvider', { id });
    return new Disposable(() => {
      if (changeSub && typeof changeSub.dispose === 'function') changeSub.dispose();
      proxyDisp.dispose();
      rpc.fireAndForget('window.unregisterFileDecorationProvider', { id });
    });
  },

  registerWebviewPanelSerializer(viewType, serializer) {
    if (typeof viewType !== 'string' || !viewType.trim()) {
      throw new Error('registerWebviewPanelSerializer requires a non-empty viewType');
    }
    if (!serializer || typeof serializer.deserializeWebviewPanel !== 'function') {
      throw new Error('registerWebviewPanelSerializer requires deserializeWebviewPanel()');
    }
    const proxyDisp = rpc.registerObjectProxy(
      'WebviewPanelSerializer',
      viewType,
      serializer,
      ['deserializeWebviewPanel'],
      { selector: viewType }
    );
    rpc.fireAndForget('window.registerWebviewPanelSerializer', { viewType });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('window.unregisterWebviewPanelSerializer', { viewType });
    });
  },

  // Webview
  createWebviewPanel(viewType, title, showOptions = {}, options = {}) {
    const id = `webview_${Date.now()}_${Math.random().toString(36).substring(2, 7)}`;
    const normalizedOptions = serializeWebviewOptions(options);
    rpc.fireAndForget('window.createWebviewPanel', {
      id,
      viewType,
      title,
      showOptions,
      options: normalizedOptions,
    });
    return rpc.createWebviewPanelProxy(id, viewType, title, normalizedOptions);
  },

  // WebviewView (Sidebar / Panel contributed views)
  registerWebviewViewProvider(viewId, provider, options = {}) {
    if (typeof viewId !== 'string' || !viewId.trim()) {
      throw new Error('registerWebviewViewProvider requires a non-empty viewId');
    }
    if (!provider || typeof provider.resolveWebviewView !== 'function') {
      throw new Error('registerWebviewViewProvider requires provider.resolveWebviewView()');
    }
    const normalizedOptions = serializeWebviewOptions(options);
    _webviewViewProviders.set(viewId, { provider, options: normalizedOptions });
    rpc.fireAndForget('window.registerWebviewViewProvider', { viewId, options: normalizedOptions });
    return new Disposable(() => {
      _webviewViewProviders.delete(viewId);
      _webviewViews.delete(viewId);
      rpc.fireAndForget('window.unregisterWebviewViewProvider', { viewId });
    });
  },

  // Custom Editors
  registerCustomEditorProvider(viewType, provider, options = {}) {
    if (typeof viewType !== 'string' || !viewType.trim()) {
      throw new Error('registerCustomEditorProvider requires a non-empty viewType string');
    }
    if (!provider || typeof provider !== 'object' || Array.isArray(provider)) {
      throw new Error('registerCustomEditorProvider requires a provider object');
    }
    const normalizedOptions = {
      webviewOptions: (options && options.webviewOptions) || {},
      supportsMultipleEditorsPerDocument: Boolean(options && options.supportsMultipleEditorsPerDocument),
    };
    const proxyDisposable = rpc.registerObjectProxy(
      'CustomEditor',
      viewType,
      provider,
      [
        'resolveCustomTextEditor',
        'resolveCustomEditor',
        'openCustomDocument',
        'saveCustomDocument',
        'saveCustomDocumentAs',
        'revertCustomDocument',
        'backupCustomDocument',
      ],
      {
        selector: viewType,
        ...normalizedOptions,
      }
    );
    rpc.fireAndForget('window.registerCustomEditorProvider', {
      viewType,
      options: normalizedOptions,
    });
    return new Disposable(() => {
      proxyDisposable.dispose();
      rpc.fireAndForget('window.unregisterCustomEditorProvider', { viewType });
    });
  },

  // Events
  onDidChangeActiveTextEditor: _onDidChangeActiveTextEditor.event,
  onDidChangeVisibleTextEditors: _onDidChangeVisibleTextEditors.event,
  onDidChangeTextEditorSelection: rpc.createEvent('window.onDidChangeTextEditorSelection'),
  onDidChangeTextEditorVisibleRanges: rpc.createEvent('window.onDidChangeTextEditorVisibleRanges'),
  onDidChangeTextEditorOptions: rpc.createEvent('window.onDidChangeTextEditorOptions'),
  onDidChangeTextEditorViewColumn: rpc.createEvent('window.onDidChangeTextEditorViewColumn'),
  onDidChangeActiveNotebookEditor: _onDidChangeActiveNotebookEditor.event,
  onDidChangeVisibleNotebookEditors: _onDidChangeVisibleNotebookEditors.event,
  onDidChangeNotebookEditorSelection: rpc.createEvent('notebooks.onDidChangeNotebookEditorSelection'),
  onDidChangeNotebookEditorVisibleRanges: rpc.createEvent('notebooks.onDidChangeNotebookEditorVisibleRanges'),
  onDidChangeActiveColorTheme: _onDidChangeActiveColorTheme.event,
  onDidChangeWindowState: _onDidChangeWindowState.event,
  onDidOpenTerminal: _onDidOpenTerminal.event,
  onDidCloseTerminal: _onDidCloseTerminal.event,
  onDidChangeActiveTerminal: _onDidChangeActiveTerminal.event,
  onDidChangeTerminalState: _onDidChangeTerminalState.event,
  onDidWriteTerminalData: _onDidWriteTerminalData.event,
  onDidChangeTerminalShellIntegration: _onDidChangeTerminalShellIntegration.event,
  onDidStartTerminalShellExecution: _onDidStartTerminalShellExecution.event,
  onDidEndTerminalShellExecution: _onDidEndTerminalShellExecution.event,

  async _handlePtyRequest(method, params) {
    const id = params && params.id;
    const entry = id ? _terminalPtys.get(id) : null;
    if (!entry || !entry.pty) {
      return { handled: false };
    }
    const { pty } = entry;
    if (method === 'window.ptyOpen') {
      if (typeof pty.open === 'function') {
        await pty.open(params.dimensions);
      }
      return { handled: true };
    }
    if (method === 'window.ptyClose') {
      if (typeof pty.close === 'function') {
        await pty.close();
      }
      return { handled: true };
    }
    if (method === 'window.ptyHandleInput') {
      if (typeof pty.handleInput === 'function') {
        await pty.handleInput(String(params.data ?? ''));
      }
      return { handled: true };
    }
    if (method === 'window.ptySetDimensions') {
      if (typeof pty.setDimensions === 'function') {
        await pty.setDimensions(params.dimensions);
      }
      return { handled: true };
    }
    return { handled: false };
  },

  async _resolveWebviewView(params) {
    const viewId = params && params.viewId;
    const entry = viewId ? _webviewViewProviders.get(viewId) : null;
    if (!entry || !entry.provider) {
      throw new Error(`WebviewViewProvider not registered: ${viewId}`);
    }
    const msgEmitter = new EventEmitter();
    const disposeEmitter = new EventEmitter();
    const visEmitter = new EventEmitter();
    let _html = '';
    let _title = (params && params.title) || undefined;
    let _description = undefined;
    let _badge = undefined;
    let _options = { enableScripts: true };
    const view = {
      viewType: viewId,
      visible: true,
      get title() { return _title; },
      set title(v) {
        _title = v;
        rpc.fireAndForget('window.setWebviewViewMeta', { viewId, title: v });
      },
      get description() { return _description; },
      set description(v) {
        _description = v;
        rpc.fireAndForget('window.setWebviewViewMeta', { viewId, description: v });
      },
      get badge() { return _badge; },
      set badge(v) {
        _badge = v;
        rpc.fireAndForget('window.setWebviewViewMeta', { viewId, badge: v });
      },
      onDidDispose: disposeEmitter.event,
      onDidChangeVisibility: visEmitter.event,
      show() {
        rpc.fireAndForget('window.showWebviewView', { viewId });
      },
      webview: {
        get options() { return _options; },
        set options(v) {
          _options = v || {};
          rpc.fireAndForget('window.setWebviewViewMeta', { viewId, options: _options });
        },
        get html() { return _html; },
        set html(v) {
          _html = String(v ?? '');
          rpc.fireAndForget('window.setWebviewViewHtml', { viewId, html: _html });
        },
        onDidReceiveMessage: msgEmitter.event,
        async postMessage(message) {
          await rpc.call('window.postMessageToWebviewView', { viewId, message });
          return true;
        },
        asWebviewUri(uri) { return toWebviewResourceUri(uri); },
        cspSource: 'rustcode-webview:',
      },
      _msgEmitter: msgEmitter,
    };
    _webviewViews.set(viewId, view);
    const { token, cleanup } = rpc.createCancellationToken(params);
    try {
      await entry.provider.resolveWebviewView(view, { state: undefined }, token);
      return { resolved: true, viewId, html: _html };
    } finally {
      cleanup();
    }
  },

  _dispatchWebviewViewMessage(payload) {
    const viewId = payload && payload.viewId;
    const view = viewId ? _webviewViews.get(viewId) : null;
    if (view && view._msgEmitter) {
      view._msgEmitter.fire(payload.message);
    }
  },

  async _handleTreeDrag(params) {
    const viewId = params && params.viewId;
    const ctrl = viewId ? _treeDndControllers.get(viewId) : null;
    if (!ctrl || typeof ctrl.handleDrag !== 'function') {
      return {};
    }
    const dt = new DataTransfer();
    const { token, cleanup } = rpc.createCancellationToken(params);
    try {
      await ctrl.handleDrag(
        Array.isArray(params.sourceElementIds) ? params.sourceElementIds : [],
        dt,
        token
      );
      return dt.toJSON();
    } finally {
      cleanup();
    }
  },

  async _handleTreeDrop(params) {
    const viewId = params && params.viewId;
    const ctrl = viewId ? _treeDndControllers.get(viewId) : null;
    if (!ctrl || typeof ctrl.handleDrop !== 'function') {
      return { dropped: false };
    }
    const dt = new DataTransfer((params && params.dataTransfer) || {});
    const { token, cleanup } = rpc.createCancellationToken(params);
    try {
      await ctrl.handleDrop(
        params ? params.targetElementId : undefined,
        dt,
        token
      );
      return { dropped: true };
    } finally {
      cleanup();
    }
  },
};

rpc.createEvent('window.onDidChangeActiveTextEditor')((payload) => {
  const editor = wrapTextEditor(payload);
  _activeTextEditor = editor;
  _activeTextEditorFromSync = Boolean(editor);
  _onDidChangeActiveTextEditor.fire(editor);
});

rpc.createEvent('window.onDidChangeVisibleTextEditors')((payload) => {
  const list = Array.isArray(payload) ? payload.map(wrapTextEditor).filter(Boolean) : [];
  _visibleTextEditors = list;
  _onDidChangeVisibleTextEditors.fire(list);
});

rpc.createEvent('window.onDidReceiveWebviewViewMessage')((payload) => {
  window._dispatchWebviewViewMessage(payload);
});

rpc.createEvent('window.quickInputEvent')((payload) => {
  const id = payload && payload.id;
  const qi = id ? _quickInputs.get(id) : null;
  if (qi && typeof qi._handleHostEvent === 'function') {
    qi._handleHostEvent(payload);
  }
});

rpc.createEvent('window.cancelProgress')((payload) => {
  const id = payload && payload.id;
  const cts = id ? _progressCancelSources.get(id) : null;
  if (cts) {
    cts.cancel();
  }
});

rpc.createEvent('window.onDidChangeActiveColorTheme')((payload) => {
  if (payload && typeof payload === 'object' && typeof payload.kind === 'number') {
    _activeColorTheme = { kind: payload.kind };
  } else if (typeof payload === 'number') {
    _activeColorTheme = { kind: payload };
  }
  _onDidChangeActiveColorTheme.fire({ ..._activeColorTheme });
});

rpc.createEvent('window.onDidChangeWindowState')((payload) => {
  if (payload && typeof payload === 'object') {
    _windowState = {
      focused: payload.focused !== undefined ? Boolean(payload.focused) : _windowState.focused,
      active: payload.active !== undefined ? Boolean(payload.active) : _windowState.active,
    };
    _onDidChangeWindowState.fire({ ..._windowState });
  }
});

rpc.createEvent('window.onDidChangeTabGroups')((payload) => {
  if (Array.isArray(payload)) {
    const prev = _tabGroupsAll;
    _tabGroupsAll = payload.map(reviveTabGroup);
    _onDidChangeTabGroups.fire({ opened: _tabGroupsAll, closed: prev, changed: [] });
  } else if (payload && typeof payload === 'object') {
    if (Array.isArray(payload.all)) {
      _tabGroupsAll = payload.all.map(reviveTabGroup);
    }
    _onDidChangeTabGroups.fire({
      opened: Array.isArray(payload.opened) ? payload.opened.map(reviveTabGroup) : [],
      closed: Array.isArray(payload.closed) ? payload.closed.map(reviveTabGroup) : [],
      changed: Array.isArray(payload.changed) ? payload.changed.map(reviveTabGroup) : [],
    });
  }
});

rpc.createEvent('window.onDidChangeTabs')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  if (Array.isArray(payload.all)) {
    _tabGroupsAll = payload.all.map(reviveTabGroup);
  }
  _onDidChangeTabs.fire({
    opened: Array.isArray(payload.opened) ? payload.opened : [],
    closed: Array.isArray(payload.closed) ? payload.closed : [],
    changed: Array.isArray(payload.changed) ? payload.changed : [],
  });
});

rpc.createEvent('notebooks.onDidChangeActiveNotebookEditor')((payload) => {
  _activeNotebookEditor = payload || undefined;
  _onDidChangeActiveNotebookEditor.fire(_activeNotebookEditor);
});

rpc.createEvent('notebooks.onDidChangeVisibleNotebookEditors')((payload) => {
  _visibleNotebookEditors = Array.isArray(payload) ? payload : [];
  _onDidChangeVisibleNotebookEditors.fire(_visibleNotebookEditors.slice());
});

rpc.createEvent('window.onDidOpenTerminal')((payload) => {
  if (!payload || typeof payload !== 'object' || !payload.id) return;
  if (_terminalProxies.has(payload.id)) return;
  const id = payload.id;
  const proxy = {
    id,
    name: payload.name || 'Terminal',
    creationOptions: payload.creationOptions || {},
    exitStatus: undefined,
    state: payload.state || { isInteractedWith: false, shell: undefined },
    get processId() {
      return rpc.call('window.getTerminalProcessId', { id }).then((r) => (typeof r === 'number' ? r : undefined));
    },
    show(preserveFocus = false) {
      rpc.fireAndForget('window.showTerminal', { id, preserveFocus: Boolean(preserveFocus) });
    },
    hide() {
      rpc.fireAndForget('window.hideTerminal', { id });
    },
    sendText(text, addNewLine = true) {
      rpc.fireAndForget('window.sendTerminalText', { id, text: String(text ?? ''), addNewLine });
    },
    dispose() {
      _terminalProxies.delete(id);
      rpc.fireAndForget('window.disposeTerminal', { id });
    },
    _setExitStatus(st) { this.exitStatus = st; },
    _setState(st) { this.state = { ...this.state, ...st }; },
  };
  _terminalProxies.set(id, proxy);
  _onDidOpenTerminal.fire(proxy);
});

rpc.createEvent('window.onDidCloseTerminal')((payload) => {
  const id = typeof payload === 'string' ? payload : (payload && payload.id);
  const term = id ? _terminalProxies.get(id) : null;
  if (!term) return;
  if (payload && typeof payload === 'object' && payload.exitStatus && typeof term._setExitStatus === 'function') {
    term._setExitStatus(payload.exitStatus);
  }
  _terminalProxies.delete(id);
  _terminalPtys.delete(id);
  if (_activeTerminal === term) {
    _activeTerminal = undefined;
    _onDidChangeActiveTerminal.fire(undefined);
  }
  _onDidCloseTerminal.fire(term);
});

rpc.createEvent('window.onDidChangeActiveTerminal')((payload) => {
  const id = typeof payload === 'string' ? payload : (payload && payload.id);
  _activeTerminal = id ? _terminalProxies.get(id) : undefined;
  _onDidChangeActiveTerminal.fire(_activeTerminal);
});

rpc.createEvent('window.onDidChangeTerminalState')((payload) => {
  const id = payload && payload.id;
  const term = id ? _terminalProxies.get(id) : null;
  if (!term) return;
  if (payload.state && typeof term._setState === 'function') {
    term._setState(payload.state);
  }
  _onDidChangeTerminalState.fire(term);
});

rpc.createEvent('window.onDidWriteTerminalData')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const term = payload.id ? _terminalProxies.get(payload.id) : payload.terminal;
  _onDidWriteTerminalData.fire({
    terminal: term,
    data: String(payload.data ?? ''),
  });
});

rpc.createEvent('window.onDidChangeTerminalShellIntegration')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const id = payload.terminalId || payload.id;
  const term = id ? _terminalProxies.get(id) : payload.terminal;
  const rawSi = payload.shellIntegration || {};
  const si = {
    cwd: typeof rawSi.cwd === 'string' ? workspace._uriFromInput(rawSi.cwd) : rawSi.cwd,
  };
  if (term && term.shellIntegration && typeof term.shellIntegration === 'object') {
    term.shellIntegration.cwd = si.cwd;
  }
  _onDidChangeTerminalShellIntegration.fire({
    terminal: term,
    shellIntegration: (term && term.shellIntegration) || si,
  });
});

rpc.createEvent('window.onDidStartTerminalShellExecution')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const id = payload.terminalId || payload.id;
  const term = id ? _terminalProxies.get(id) : payload.terminal;
  const rawExec = payload.execution || {};
  const execution = {
    commandLine: rawExec.commandLine || { value: String(payload.commandLine ?? '') },
    cwd: typeof rawExec.cwd === 'string' ? workspace._uriFromInput(rawExec.cwd) : rawExec.cwd,
  };
  _onDidStartTerminalShellExecution.fire({
    terminal: term,
    shellIntegration: term && term.shellIntegration,
    execution,
  });
});

rpc.createEvent('window.onDidEndTerminalShellExecution')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  const id = payload.terminalId || payload.id;
  const term = id ? _terminalProxies.get(id) : payload.terminal;
  const rawExec = payload.execution || {};
  const execution = {
    commandLine: rawExec.commandLine || { value: String(payload.commandLine ?? '') },
  };
  _onDidEndTerminalShellExecution.fire({
    terminal: term,
    shellIntegration: term && term.shellIntegration,
    execution,
    exitCode: typeof payload.exitCode === 'number' ? payload.exitCode : undefined,
  });
});

if (typeof rpc.registerInitHook === 'function') {
  rpc.registerInitHook(async () => {
    try {
      const active = await rpc.call('window.getActiveTextEditor');
      if (active && typeof active === 'object' && !_activeTextEditor) {
        _activeTextEditor = wrapTextEditor(active);
      }
    } catch (_) {}
    try {
      const visible = await rpc.call('window.getVisibleTextEditors');
      if (Array.isArray(visible) && _visibleTextEditors.length === 0) {
        _visibleTextEditors = visible.map(wrapTextEditor).filter(Boolean);
      }
    } catch (_) {}
    try {
      const theme = await rpc.call('window.getActiveColorTheme');
      if (theme && typeof theme.kind === 'number') {
        _activeColorTheme = { kind: theme.kind };
      }
    } catch (_) {}
    try {
      const st = await rpc.call('window.getWindowState');
      if (st && typeof st === 'object') {
        _windowState = { focused: Boolean(st.focused), active: Boolean(st.active) };
      }
    } catch (_) {}
    try {
      const groups = await rpc.call('window.getTabGroups');
      if (Array.isArray(groups) && groups.length > 0) {
        _tabGroupsAll = groups.map(reviveTabGroup);
      }
    } catch (_) {}
  });
}

module.exports = window;
