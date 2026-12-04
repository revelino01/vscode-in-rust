// vscode.notebooks API and notebook types implementation

const rpc = require('../rpc-bridge');
const { Disposable, CancellationTokenSource } = require('./types');

let nextCellStatusBarProviderId = 1;

function _encodeUtf8(str) {
  const input = typeof str === 'string' ? str : String(str ?? '');
  if (typeof TextEncoder !== 'undefined') {
    return new TextEncoder().encode(input);
  }
  const bytes = [];
  for (let i = 0; i < input.length; i++) {
    let code = input.charCodeAt(i);
    if (code < 0x80) {
      bytes.push(code);
    } else if (code < 0x800) {
      bytes.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
    } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < input.length) {
      const low = input.charCodeAt(++i);
      code = 0x10000 + (((code & 0x3ff) << 10) | (low & 0x3ff));
      bytes.push(
        0xf0 | (code >> 18),
        0x80 | ((code >> 12) & 0x3f),
        0x80 | ((code >> 6) & 0x3f),
        0x80 | (code & 0x3f)
      );
    } else {
      bytes.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
    }
  }
  return new Uint8Array(bytes);
}

const NotebookCellKind = {
  Markup: 1,
  Code: 2,
};

const NotebookCellStatusBarAlignment = {
  Left: 1,
  Right: 2,
};

class NotebookCellStatusBarItem {
  constructor(text, alignment) {
    this.text = String(text ?? '');
    this.alignment = alignment || NotebookCellStatusBarAlignment.Left;
    this.command = undefined;
    this.tooltip = undefined;
    this.priority = undefined;
    this.accessibilityInformation = undefined;
  }
}

class NotebookCellOutputItem {
  constructor(data, mime) {
    if (data instanceof Uint8Array) {
      this.data = data;
    } else if (Array.isArray(data)) {
      this.data = Uint8Array.from(data);
    } else if (typeof data === 'string') {
      this.data = _encodeUtf8(data);
    } else if (data && typeof data.byteLength === 'number') {
      this.data = new Uint8Array(data);
    } else {
      this.data = new Uint8Array(0);
    }
    this.mime = mime;
  }

  static text(value, mime = 'text/plain') {
    return new NotebookCellOutputItem(_encodeUtf8(value), mime);
  }

  static json(value, mime = 'application/json') {
    return new NotebookCellOutputItem(_encodeUtf8(JSON.stringify(value, null, 1)), mime);
  }

  static stdout(value) {
    return new NotebookCellOutputItem(_encodeUtf8(value), 'application/vnd.code.notebook.stdout');
  }

  static stderr(value) {
    return new NotebookCellOutputItem(_encodeUtf8(value), 'application/vnd.code.notebook.stderr');
  }

  static error(err) {
    const payload = {
      name: (err && err.name) || 'Error',
      message: (err && err.message) || String(err || ''),
      stack: (err && err.stack) || '',
    };
    return NotebookCellOutputItem.json(payload, 'application/vnd.code.notebook.error');
  }

  toJSON() {
    return {
      mime: this.mime,
      data: Array.from(this.data),
    };
  }
}

class NotebookCellOutput {
  constructor(items, metadata) {
    this.items = Array.isArray(items) ? items : items ? [items] : [];
    this.metadata = metadata;
  }

  toJSON() {
    return {
      items: this.items,
      metadata: this.metadata,
    };
  }
}

class NotebookCellData {
  constructor(kind, value, languageId) {
    this.kind = kind;
    this.value = value;
    this.languageId = languageId;
    this.outputs = [];
    this.metadata = undefined;
    this.executionSummary = undefined;
  }
}

class NotebookData {
  constructor(cells = []) {
    this.cells = cells;
    this.metadata = undefined;
  }
}

class NotebookRange {
  constructor(start, end) {
    this.start = start;
    this.end = end;
  }

  get isEmpty() {
    return this.start >= this.end;
  }

  with(change) {
    return new NotebookRange(
      change && change.start !== undefined ? change.start : this.start,
      change && change.end !== undefined ? change.end : this.end
    );
  }
}

class NotebookEdit {
  constructor(range, newCells) {
    this.range = range;
    this.newCells = newCells || [];
    this.newCellMetadata = undefined;
    this.newNotebookMetadata = undefined;
  }

  static replaceCells(range, newCells) {
    return new NotebookEdit(range, newCells);
  }

  static insertCells(index, newCells) {
    return new NotebookEdit(new NotebookRange(index, index), newCells);
  }

  static deleteCells(range) {
    return new NotebookEdit(range, []);
  }

  static updateCellMetadata(index, newCellMetadata) {
    const edit = new NotebookEdit(new NotebookRange(index, index + 1), []);
    edit.newCellMetadata = newCellMetadata;
    return edit;
  }

  static updateNotebookMetadata(newNotebookMetadata) {
    const edit = new NotebookEdit(new NotebookRange(0, 0), []);
    edit.newNotebookMetadata = newNotebookMetadata;
    return edit;
  }
}

class NotebookCellExecution {
  constructor(controllerId, cell) {
    this._controllerId = controllerId;
    this.cell = cell;
    this._cts = new CancellationTokenSource();
    this.token = this._cts.token;
    this.executionOrder = undefined;
  }

  _cellMeta() {
    const c = this.cell || {};
    return {
      notebookUri:
        (c.notebook && c.notebook.uri && c.notebook.uri.toString()) ||
        c.notebookUri ||
        '',
      cellIndex: typeof c.index === 'number' ? c.index : 0,
    };
  }

  start(startTime) {
    const meta = this._cellMeta();
    rpc.fireAndForget('notebooks.updateExecution', {
      controllerId: this._controllerId,
      notebookUri: meta.notebookUri,
      cellIndex: meta.cellIndex,
      state: 'start',
      executionOrder: this.executionOrder,
      startTime: startTime !== undefined ? startTime : Date.now(),
    });
  }

  end(success, endTime) {
    const meta = this._cellMeta();
    rpc.fireAndForget('notebooks.updateExecution', {
      controllerId: this._controllerId,
      notebookUri: meta.notebookUri,
      cellIndex: meta.cellIndex,
      state: 'end',
      success: success !== false,
      executionOrder: this.executionOrder,
      endTime: endTime !== undefined ? endTime : Date.now(),
    });
  }

  clearOutput(cell) {
    const target = cell || this.cell;
    const notebookUri =
      (target && target.notebook && target.notebook.uri && target.notebook.uri.toString()) ||
      (target && target.notebookUri) ||
      '';
    const cellIndex = target && typeof target.index === 'number' ? target.index : 0;
    return rpc.call('notebooks.updateCellOutputs', {
      controllerId: this._controllerId,
      notebookUri,
      cellIndex,
      outputs: [],
    }).catch((err) => {
      if (err && err.code === 'ERR_RPC_CLOSED') {
        return undefined;
      }
      throw err;
    });
  }

  replaceOutput(out, cell) {
    const target = cell || this.cell;
    const notebookUri =
      (target && target.notebook && target.notebook.uri && target.notebook.uri.toString()) ||
      (target && target.notebookUri) ||
      '';
    const cellIndex = target && typeof target.index === 'number' ? target.index : 0;
    const outputs = Array.isArray(out) ? out : out ? [out] : [];
    return rpc.call('notebooks.updateCellOutputs', {
      controllerId: this._controllerId,
      notebookUri,
      cellIndex,
      outputs,
    }).catch((err) => {
      if (err && err.code === 'ERR_RPC_CLOSED') {
        return undefined;
      }
      throw err;
    });
  }

  appendOutput(out, cell) {
    const target = cell || this.cell;
    const notebookUri =
      (target && target.notebook && target.notebook.uri && target.notebook.uri.toString()) ||
      (target && target.notebookUri) ||
      '';
    const cellIndex = target && typeof target.index === 'number' ? target.index : 0;
    const outputs = Array.isArray(out) ? out : out ? [out] : [];
    return rpc.call('notebooks.appendCellOutputs', {
      controllerId: this._controllerId,
      notebookUri,
      cellIndex,
      outputs,
    }).catch((err) => {
      if (err && err.code === 'ERR_RPC_CLOSED') {
        return undefined;
      }
      throw err;
    });
  }
}

class NotebookController {
  constructor(id, notebookType, label, handler) {
    this.id = id;
    this.notebookType = notebookType;
    this._label = label;
    this._description = undefined;
    this._detail = undefined;
    this._supportedLanguages = [];
    this._supportsExecutionOrder = false;
    this.executeHandler = handler;
    this.interruptHandler = undefined;
    this.onDidChangeSelectedNotebooks = rpc.createEvent(
      `notebooks.onDidChangeSelectedNotebooks.${id}`
    );
    this._onDispose = null;
    this._ready = false;
  }

  _syncMeta() {
    if (!this._ready) return;
    rpc.fireAndForget('notebooks.updateController', {
      id: this.id,
      label: this._label,
      description: this._description,
      detail: this._detail,
      supportedLanguages: this._supportedLanguages,
      supportsExecutionOrder: this._supportsExecutionOrder,
    });
  }

  get label() { return this._label; }
  set label(v) { this._label = String(v ?? ''); this._syncMeta(); }

  get description() { return this._description; }
  set description(v) { this._description = v; this._syncMeta(); }

  get detail() { return this._detail; }
  set detail(v) { this._detail = v; this._syncMeta(); }

  get supportedLanguages() { return this._supportedLanguages; }
  set supportedLanguages(v) { this._supportedLanguages = Array.isArray(v) ? v.slice() : []; this._syncMeta(); }

  get supportsExecutionOrder() { return this._supportsExecutionOrder; }
  set supportsExecutionOrder(v) { this._supportsExecutionOrder = Boolean(v); this._syncMeta(); }

  createNotebookCellExecution(cell) {
    return new NotebookCellExecution(this.id, cell);
  }

  updateNotebookAffinity(notebook, affinity) {
    const uri = notebook && notebook.uri ? notebook.uri.toString() : String(notebook || '');
    rpc.fireAndForget('notebooks.updateControllerAffinity', {
      id: this.id,
      notebookUri: uri,
      affinity,
    });
  }

  dispose() {
    this._ready = false;
    if (typeof this._onDispose === 'function') {
      this._onDispose();
      this._onDispose = null;
    }
  }
}

const notebooks = {
  registerNotebookSerializer(notebookType, serializer, options = {}) {
    const proxyDisp = rpc.registerObjectProxy(
      'NotebookSerializer',
      notebookType,
      serializer,
      ['deserializeNotebook', 'serializeNotebook'],
      { selector: notebookType, notebookType, options }
    );
    rpc.fireAndForget('notebooks.registerSerializer', {
      id: notebookType,
      notebookType,
      options,
    });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('notebooks.unregisterSerializer', {
        id: notebookType,
        notebookType,
      });
    });
  },

  createNotebookController(id, notebookType, label, handler) {
    const controller = new NotebookController(id, notebookType, label, handler);
    const proxyDisp = rpc.registerObjectProxy(
      'NotebookController',
      id,
      {
        execute: (cells, notebook) => {
          if (typeof controller.executeHandler === 'function') {
            return controller.executeHandler(cells, notebook, controller);
          }
          return undefined;
        },
        interrupt: (notebook) => {
          if (typeof controller.interruptHandler === 'function') {
            return controller.interruptHandler(notebook);
          }
          return undefined;
        },
      },
      ['execute', 'interrupt'],
      { selector: notebookType, id, notebookType, label }
    );
    rpc.fireAndForget('notebooks.createController', {
      id,
      notebookType,
      label,
      supportedLanguages: controller.supportedLanguages,
      supportsExecutionOrder: controller.supportsExecutionOrder,
    });
    controller._ready = true;
    controller._onDispose = () => {
      proxyDisp.dispose();
      rpc.fireAndForget('notebooks.disposeController', { id });
    };
    return controller;
  },

  createNotebookCellExecution(cell, controllerId = 'default') {
    return new NotebookCellExecution(controllerId, cell);
  },

  createRendererMessaging(rendererId) {
    const id = String(rendererId || '');
    const onDidReceiveMessage = rpc.createEvent(`notebooks.onDidReceiveRendererMessage.${id}`);
    return {
      onDidReceiveMessage,
      async postMessage(message, editor) {
        const editorId = editor && editor.id ? editor.id : undefined;
        const notebookUri = editor && editor.notebook && editor.notebook.uri
          ? editor.notebook.uri.toString()
          : undefined;
        const res = await rpc.call('notebooks.postRendererMessage', {
          rendererId: id,
          message,
          editorId,
          notebookUri,
        });
        return res === null ? true : Boolean(res);
      },
    };
  },

  registerNotebookCellStatusBarItemProvider(notebookType, provider) {
    const id = `nb_status_${nextCellStatusBarProviderId++}`;
    const proxyDisp = rpc.registerObjectProxy(
      'NotebookCellStatusBarItemProvider',
      id,
      provider,
      ['provideCellStatusBarItems'],
      { selector: notebookType, notebookType }
    );
    rpc.fireAndForget('notebooks.registerCellStatusBarItemProvider', { id, notebookType });
    return new Disposable(() => {
      proxyDisp.dispose();
      rpc.fireAndForget('notebooks.unregisterCellStatusBarItemProvider', { id, notebookType });
    });
  },

  // Compatibility aliases kept here; canonical VS Code events are also exposed on window and workspace
  onDidOpenNotebookDocument: rpc.createEvent('notebooks.onDidOpenNotebookDocument'),
  onDidCloseNotebookDocument: rpc.createEvent('notebooks.onDidCloseNotebookDocument'),
  onDidChangeNotebookDocument: rpc.createEvent('notebooks.onDidChangeNotebookDocument'),
  onDidSaveNotebookDocument: rpc.createEvent('notebooks.onDidSaveNotebookDocument'),
  onDidChangeActiveNotebookEditor: rpc.createEvent('notebooks.onDidChangeActiveNotebookEditor'),
  onDidChangeVisibleNotebookEditors: rpc.createEvent('notebooks.onDidChangeVisibleNotebookEditors'),
  onDidChangeNotebookEditorSelection: rpc.createEvent('notebooks.onDidChangeNotebookEditorSelection'),
};

module.exports = {
  notebooks,
  NotebookCellKind,
  NotebookCellStatusBarAlignment,
  NotebookCellStatusBarItem,
  NotebookCellData,
  NotebookData,
  NotebookCellOutput,
  NotebookCellOutputItem,
  NotebookRange,
  NotebookEdit,
  NotebookController,
  NotebookCellExecution,
};
