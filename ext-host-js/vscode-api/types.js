// VS Code API types implemented in JavaScript for extension compatibility.

class Position {
  constructor(line, character) {
    this.line = Math.max(0, Number.isFinite(line) ? Math.trunc(line) : 0);
    this.character = Math.max(0, Number.isFinite(character) ? Math.trunc(character) : 0);
  }

  isBefore(other) {
    if (this.line < other.line) return true;
    if (this.line > other.line) return false;
    return this.character < other.character;
  }

  isBeforeOrEqual(other) {
    return this.isBefore(other) || this.isEqual(other);
  }

  isAfter(other) {
    return !this.isBeforeOrEqual(other);
  }

  isAfterOrEqual(other) {
    return !this.isBefore(other);
  }

  isEqual(other) {
    return this.line === other.line && this.character === other.character;
  }

  compareTo(other) {
    if (this.line < other.line) return -1;
    if (this.line > other.line) return 1;
    if (this.character < other.character) return -1;
    if (this.character > other.character) return 1;
    return 0;
  }

  translate(lineDeltaOrChange = 0, characterDelta = 0) {
    if (lineDeltaOrChange && typeof lineDeltaOrChange === 'object') {
      return new Position(
        this.line + (lineDeltaOrChange.lineDelta || 0),
        this.character + (lineDeltaOrChange.characterDelta || 0)
      );
    }
    return new Position(this.line + lineDeltaOrChange, this.character + characterDelta);
  }

  with(lineOrChange, character) {
    if (lineOrChange && typeof lineOrChange === 'object') {
      return new Position(
        lineOrChange.line !== undefined ? lineOrChange.line : this.line,
        lineOrChange.character !== undefined ? lineOrChange.character : this.character
      );
    }
    return new Position(
      lineOrChange !== undefined ? lineOrChange : this.line,
      character !== undefined ? character : this.character
    );
  }
}

function toPositionObj(p) {
  if (p instanceof Position) return p;
  if (p && typeof p === 'object') {
    return new Position(p.line || 0, p.character || 0);
  }
  return new Position(0, 0);
}

class Range {
  constructor(startLineOrStart, startCharOrEnd, endLine, endChar) {
    let start;
    let end;
    if (
      startLineOrStart &&
      typeof startLineOrStart === 'object' &&
      startCharOrEnd &&
      typeof startCharOrEnd === 'object'
    ) {
      start = toPositionObj(startLineOrStart);
      end = toPositionObj(startCharOrEnd);
    } else {
      start = new Position(startLineOrStart, startCharOrEnd);
      end = new Position(endLine, endChar);
    }
    if (start.isBeforeOrEqual(end)) {
      this.start = start;
      this.end = end;
    } else {
      this.start = end;
      this.end = start;
    }
  }

  get isEmpty() {
    return this.start.isEqual(this.end);
  }

  get isSingleLine() {
    return this.start.line === this.end.line;
  }

  contains(positionOrRange) {
    if (positionOrRange instanceof Range || (positionOrRange && positionOrRange.start && positionOrRange.end)) {
      return this.contains(positionOrRange.start) && this.contains(positionOrRange.end);
    }
    const pos = toPositionObj(positionOrRange);
    return pos.isAfterOrEqual(this.start) && pos.isBeforeOrEqual(this.end);
  }

  isEqual(other) {
    return Boolean(other && this.start.isEqual(other.start) && this.end.isEqual(other.end));
  }

  intersection(other) {
    if (!other) return undefined;
    const start = this.start.isAfter(other.start) ? this.start : toPositionObj(other.start);
    const end = this.end.isBefore(other.end) ? this.end : toPositionObj(other.end);
    if (start.isAfter(end)) {
      return undefined;
    }
    return new Range(start, end);
  }

  union(other) {
    const start = this.start.isBefore(other.start) ? this.start : toPositionObj(other.start);
    const end = this.end.isAfter(other.end) ? this.end : toPositionObj(other.end);
    return new Range(start, end);
  }

  with(startOrChange, end) {
    if (
      startOrChange &&
      typeof startOrChange === 'object' &&
      !(startOrChange instanceof Position) &&
      ('start' in startOrChange || 'end' in startOrChange)
    ) {
      return new Range(
        startOrChange.start !== undefined ? startOrChange.start : this.start,
        startOrChange.end !== undefined ? startOrChange.end : this.end
      );
    }
    return new Range(
      startOrChange !== undefined ? startOrChange : this.start,
      end !== undefined ? end : this.end
    );
  }
}

class Selection extends Range {
  constructor(anchorLineOrAnchor, anchorCharOrActive, activeLine, activeChar) {
    super(anchorLineOrAnchor, anchorCharOrActive, activeLine, activeChar);
    if (
      anchorLineOrAnchor &&
      typeof anchorLineOrAnchor === 'object' &&
      anchorCharOrActive &&
      typeof anchorCharOrActive === 'object'
    ) {
      this.anchor = toPositionObj(anchorLineOrAnchor);
      this.active = toPositionObj(anchorCharOrActive);
    } else {
      this.anchor = new Position(anchorLineOrAnchor, anchorCharOrActive);
      this.active = new Position(activeLine, activeChar);
    }
  }

  get isReversed() {
    return this.anchor.isAfter(this.active);
  }
}

function isAsciiAlpha(code) {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
}

function hasWindowsDrivePrefix(str, offset) {
  return (
    str.length >= offset + 2 &&
    isAsciiAlpha(str.charCodeAt(offset)) &&
    str.charCodeAt(offset + 1) === 58 &&
    (str.length === offset + 2 || str.charCodeAt(offset + 2) === 47)
  );
}

function hasUriSchemeStr(str) {
  const colonIdx = str.indexOf(':');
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

function safeDecodeUriPath(p) {
  if (typeof p !== 'string' || p.indexOf('%') === -1) {
    return p;
  }
  return p.replace(/%(?:[0-9A-Fa-f]{2})+/g, (seq) => {
    try {
      return decodeURIComponent(seq);
    } catch {
      return seq;
    }
  });
}

function encodeUriPath(p) {
  if (typeof p !== 'string' || !p) {
    return '';
  }
  try {
    return encodeURI(p).replace(/#/g, '%23').replace(/\?/g, '%3F');
  } catch {
    return p;
  }
}

function normalizePosixJoinPath(basePath, segments) {
  const rawBase = typeof basePath === 'string' ? basePath.split('\\').join('/') : '';
  const hasLeadingSlash = rawBase.startsWith('/');
  let drivePrefix = '';
  let workBase = rawBase;
  if (hasLeadingSlash && hasWindowsDrivePrefix(rawBase, 1)) {
    drivePrefix = rawBase.slice(0, 3); // e.g. '/C:'
    workBase = rawBase.slice(3);
  }
  const parts = [];
  const allParts = workBase.split('/');
  for (const seg of segments) {
    if (seg === undefined || seg === null) continue;
    const s = String(seg).split('\\').join('/');
    for (const piece of s.split('/')) {
      allParts.push(piece);
    }
  }
  for (const part of allParts) {
    if (!part || part === '.') {
      continue;
    }
    if (part === '..') {
      if (parts.length > 0 && parts[parts.length - 1] !== '..') {
        parts.pop();
      } else if (!hasLeadingSlash && !drivePrefix) {
        parts.push('..');
      }
    } else {
      parts.push(part);
    }
  }
  if (drivePrefix) {
    return `${drivePrefix}/${parts.join('/')}`;
  }
  if (hasLeadingSlash) {
    return '/' + parts.join('/');
  }
  return parts.join('/');
}

class Uri {
  constructor(scheme, authority, path, query, fragment) {
    this.scheme = scheme !== undefined && scheme !== null ? String(scheme) : 'file';
    this.authority = authority !== undefined && authority !== null ? String(authority) : '';
    this.path = path !== undefined && path !== null ? String(path) : '';
    this.query = query !== undefined && query !== null ? String(query) : '';
    this.fragment = fragment !== undefined && fragment !== null ? String(fragment) : '';
  }

  get fsPath() {
    const decodedPath = safeDecodeUriPath(this.path);
    if (this.scheme === 'file') {
      if (
        this.authority &&
        this.authority.toLowerCase() !== 'localhost' &&
        decodedPath.length > 1
      ) {
        const winTail = decodedPath.split('/').join('\\');
        return `\\\\${this.authority}${winTail}`;
      }
      if (decodedPath.startsWith('/') && hasWindowsDrivePrefix(decodedPath, 1)) {
        const winPath = decodedPath.slice(1).split('/').join('\\');
        return winPath.length === 2 ? `${winPath}\\` : winPath;
      }
    }
    return decodedPath;
  }

  with(change) {
    if (!change || typeof change !== 'object') {
      return this;
    }
    const scheme = change.scheme === undefined ? this.scheme : (change.scheme === null ? '' : String(change.scheme));
    const authority = change.authority === undefined ? this.authority : (change.authority === null ? '' : String(change.authority));
    const path = change.path === undefined ? this.path : (change.path === null ? '' : String(change.path));
    const query = change.query === undefined ? this.query : (change.query === null ? '' : String(change.query));
    const fragment = change.fragment === undefined ? this.fragment : (change.fragment === null ? '' : String(change.fragment));
    if (
      scheme === this.scheme &&
      authority === this.authority &&
      path === this.path &&
      query === this.query &&
      fragment === this.fragment
    ) {
      return this;
    }
    return new Uri(scheme, authority, path, query, fragment);
  }

  static isUri(thing) {
    if (thing instanceof Uri) {
      return true;
    }
    if (!thing || typeof thing !== 'object') {
      return false;
    }
    return (
      typeof thing.scheme === 'string' &&
      typeof thing.authority === 'string' &&
      typeof thing.path === 'string' &&
      typeof thing.query === 'string' &&
      typeof thing.fragment === 'string' &&
      typeof thing.fsPath === 'string' &&
      typeof thing.with === 'function' &&
      typeof thing.toString === 'function'
    );
  }

  static joinPath(base, ...pathSegments) {
    const baseUri = coerceUri(base);
    if (!pathSegments || pathSegments.length === 0) {
      return baseUri;
    }
    const joinedPath = normalizePosixJoinPath(baseUri.path || '/', pathSegments);
    return baseUri.with({ path: joinedPath });
  }

  static file(path) {
    const raw = typeof path === 'string' ? path : String(path || '');
    const normalized = raw.split('\\').join('/');
    if (normalized.startsWith('//')) {
      const idx = normalized.indexOf('/', 2);
      if (idx === -1) {
        return new Uri('file', normalized.slice(2), '', '', '');
      }
      return new Uri('file', normalized.slice(2, idx), normalized.slice(idx), '', '');
    }
    if (hasWindowsDrivePrefix(normalized, 0)) {
      const withSlash = normalized.length === 2 ? `/${normalized}/` : `/${normalized}`;
      return new Uri('file', '', withSlash, '', '');
    }
    return new Uri('file', '', normalized, '', '');
  }

  static parse(value, strict = false) {
    const str = typeof value === 'string' ? value : String(value || '');
    const slashNorm = str.split('\\').join('/');
    if (!strict && hasWindowsDrivePrefix(slashNorm, 0)) {
      return Uri.file(str);
    }
    try {
      const u = new URL(str);
      const query = u.search ? u.search.slice(1) : '';
      const fragment = u.hash ? u.hash.slice(1) : '';
      return new Uri(
        u.protocol.replace(':', ''),
        u.host,
        safeDecodeUriPath(u.pathname),
        query,
        fragment
      );
    } catch {
      if (strict) {
        throw new Error(`Invalid URI: ${str}`);
      }
      return new Uri('file', '', str, '', '');
    }
  }

  static from(components = {}) {
    return new Uri(
      components.scheme !== undefined ? components.scheme : 'file',
      components.authority || '',
      components.path || '',
      components.query || '',
      components.fragment || ''
    );
  }

  toString(skipEncoding = false) {
    const pathPart = skipEncoding ? this.path : encodeUriPath(this.path);
    const hasAuthority = Boolean(this.authority && this.authority.length > 0);
    const useDoubleSlash =
      this.scheme === 'file' || hasAuthority || pathPart.startsWith('//');
    let out = useDoubleSlash
      ? `${this.scheme}://${this.authority}${
          hasAuthority && pathPart && !pathPart.startsWith('/') ? `/${pathPart}` : pathPart
        }`
      : `${this.scheme}:${pathPart}`;
    if (this.query) {
      out += this.query.startsWith('?') ? this.query : `?${this.query}`;
    }
    if (this.fragment) {
      out += this.fragment.startsWith('#') ? this.fragment : `#${this.fragment}`;
    }
    return out;
  }

  toJSON() {
    return {
      $mid: 1,
      scheme: this.scheme,
      authority: this.authority,
      path: this.path,
      query: this.query,
      fragment: this.fragment,
    };
  }
}

function coerceUri(value) {
  if (value instanceof Uri) {
    return value;
  }
  if (Uri.isUri(value)) {
    return Uri.from(value);
  }
  if (typeof value === 'string') {
    return hasUriSchemeStr(value) ? Uri.parse(value) : Uri.file(value);
  }
  if (value && typeof value === 'object' && typeof value.scheme === 'string') {
    return Uri.from(value);
  }
  return Uri.file(String(value || ''));
}

class Disposable {
  constructor(callOnDispose) {
    this.callOnDispose = callOnDispose;
  }

  dispose() {
    if (typeof this.callOnDispose === 'function') {
      const fn = this.callOnDispose;
      this.callOnDispose = null;
      fn();
    }
  }

  static from(...disposables) {
    return new Disposable(() => {
      for (const d of disposables) {
        if (d && typeof d.dispose === 'function') {
          d.dispose();
        }
      }
    });
  }
}

class CancellationToken {
  constructor(cancelled = false) {
    this.isCancellationRequested = Boolean(cancelled);
    this._listeners = [];
  }

  _cancel() {
    if (!this.isCancellationRequested) {
      this.isCancellationRequested = true;
      const snapshot = this._listeners.slice();
      this._listeners.length = 0;
      for (const fn of snapshot) {
        try {
          fn();
        } catch (err) {
          console.error('[RustCode ExtHost] Error in cancellation listener:', err);
        }
      }
    }
  }

  onCancellationRequested(listener, thisArgs, disposables) {
    const fn = thisArgs !== undefined && thisArgs !== null ? listener.bind(thisArgs) : listener;
    let disp;
    if (this.isCancellationRequested) {
      try {
        fn();
      } catch (err) {
        console.error('[RustCode ExtHost] Error in cancellation listener:', err);
      }
      disp = new Disposable(() => {});
    } else {
      this._listeners.push(fn);
      disp = new Disposable(() => {
        const idx = this._listeners.indexOf(fn);
        if (idx !== -1) this._listeners.splice(idx, 1);
      });
    }
    if (Array.isArray(disposables)) {
      disposables.push(disp);
    }
    return disp;
  }
}

CancellationToken.None = Object.freeze({
  isCancellationRequested: false,
  onCancellationRequested(_listener, _thisArgs, disposables) {
    const disp = new Disposable(() => {});
    if (Array.isArray(disposables)) {
      disposables.push(disp);
    }
    return disp;
  },
});

CancellationToken.Cancelled = Object.freeze({
  isCancellationRequested: true,
  onCancellationRequested(listener, thisArgs, disposables) {
    const fn = thisArgs !== undefined && thisArgs !== null ? listener.bind(thisArgs) : listener;
    try {
      fn();
    } catch (_) {}
    const disp = new Disposable(() => {});
    if (Array.isArray(disposables)) {
      disposables.push(disp);
    }
    return disp;
  },
});

class CancellationError extends Error {
  constructor() {
    super('Canceled');
    this.name = 'Canceled';
  }
}

class CancellationTokenSource {
  constructor() {
    this.token = new CancellationToken();
  }

  cancel() {
    this.token._cancel();
  }

  dispose() {
    this.cancel();
  }
}

const DiagnosticSeverity = {
  Error: 0,
  Warning: 1,
  Information: 2,
  Hint: 3,
};

const DiagnosticTag = {
  Unnecessary: 1,
  Deprecated: 2,
};

class DiagnosticRelatedInformation {
  constructor(location, message) {
    this.location = location;
    this.message = String(message ?? '');
  }

  toJSON() {
    return {
      location: this.location && typeof this.location.toJSON === 'function'
        ? this.location.toJSON()
        : this.location,
      message: this.message,
    };
  }
}

class Diagnostic {
  constructor(range, message, severity = DiagnosticSeverity.Error) {
    this.range = range;
    this.message = message;
    this.severity = severity;
    this.source = '';
    this.code = undefined;
    this.relatedInformation = undefined;
    this.tags = undefined;
  }
}

const CompletionItemKind = {
  Text: 0,
  Method: 1,
  Function: 2,
  Constructor: 3,
  Field: 4,
  Variable: 5,
  Class: 6,
  Interface: 7,
  Module: 8,
  Property: 9,
  Unit: 10,
  Value: 11,
  Enum: 12,
  Keyword: 13,
  Snippet: 14,
  Color: 15,
  File: 16,
  Reference: 17,
  Folder: 18,
  EnumMember: 19,
  Constant: 20,
  Struct: 21,
  Event: 22,
  Operator: 23,
  TypeParameter: 24,
  User: 25,
  Issue: 26,
};

const CompletionItemTag = {
  Deprecated: 1,
};

const CompletionTriggerKind = {
  Invoke: 0,
  TriggerCharacter: 1,
  TriggerForIncompleteCompletions: 2,
};

class CompletionItem {
  constructor(label, kind = CompletionItemKind.Text) {
    this.label = label;
    this.kind = kind;
    this.tags = undefined;
    this.detail = '';
    this.documentation = '';
    this.sortText = undefined;
    this.filterText = undefined;
    this.preselect = undefined;
    this.insertText = undefined;
    this.range = undefined;
    this.commitCharacters = undefined;
    this.keepWhitespace = undefined;
    this.additionalTextEdits = undefined;
    this.command = undefined;
  }
}

class CompletionList {
  constructor(items = [], isIncomplete = false) {
    this.isIncomplete = Boolean(isIncomplete);
    this.items = Array.isArray(items) ? items : [];
  }
}

class Hover {
  constructor(contents, range) {
    this.contents = Array.isArray(contents) ? contents : [contents];
    this.range = range;
  }
}

const StatusBarAlignment = {
  Left: 1,
  Right: 2,
};

function ThemeColor(id) {
  if (!(this instanceof ThemeColor)) {
    return new ThemeColor(id);
  }
  this.id = id;
}

function ThemeIcon(id, color) {
  if (!(this instanceof ThemeIcon)) {
    return new ThemeIcon(id, color);
  }
  this.id = id;
  this.color = color;
}

ThemeIcon.File = new ThemeIcon('file');
ThemeIcon.Folder = new ThemeIcon('folder');

const SNIPPET_TEXT_ESCAPE_RE = new RegExp('[\\$\\\\}]', 'g');
const SNIPPET_CHOICE_ESCAPE_RE = new RegExp('[,|\\\\]', 'g');

class SnippetString {
  constructor(value = '') {
    this.value = String(value ?? '');
  }

  appendText(string) {
    this.value += String(string ?? '').replace(SNIPPET_TEXT_ESCAPE_RE, '\\$&');
    return this;
  }

  appendTabstop(number = 0) {
    this.value += `$${number}`;
    return this;
  }

  appendPlaceholder(value, number) {
    const idx = number !== undefined ? number : 1;
    if (typeof value === 'function') {
      const nested = new SnippetString();
      value(nested);
      this.value += '${' + idx + ':' + nested.value + '}';
    } else {
      const escaped = String(value ?? '').replace(SNIPPET_TEXT_ESCAPE_RE, '\\$&');
      this.value += '${' + idx + ':' + escaped + '}';
    }
    return this;
  }

  appendChoice(values, number) {
    const idx = number !== undefined ? number : 1;
    const escaped = (Array.isArray(values) ? values : [])
      .map((v) => String(v ?? '').replace(SNIPPET_CHOICE_ESCAPE_RE, '\\$&'))
      .join(',');
    this.value += '${' + idx + '|' + escaped + '|}';
    return this;
  }

  appendVariable(name, defaultValue) {
    if (typeof defaultValue === 'function') {
      const nested = new SnippetString();
      defaultValue(nested);
      this.value += '${' + name + ':' + nested.value + '}';
    } else if (defaultValue !== undefined) {
      const escaped = String(defaultValue).replace(SNIPPET_TEXT_ESCAPE_RE, '\\$&');
      this.value += '${' + name + ':' + escaped + '}';
    } else {
      this.value += '${' + name + '}';
    }
    return this;
  }
}

class TextEdit {
  constructor(range, newText) {
    this.range = range;
    this.newText = newText;
    this.newEol = undefined;
  }

  static replace(range, newText) {
    return new TextEdit(range, newText);
  }

  static insert(position, newText) {
    return new TextEdit(new Range(position, position), newText);
  }

  static delete(range) {
    return new TextEdit(range, '');
  }

  static setEndOfLine(eol) {
    const edit = new TextEdit(new Range(0, 0, 0, 0), '');
    edit.newEol = eol;
    return edit;
  }
}

class SnippetTextEdit {
  constructor(range, snippet) {
    this.range = range;
    this.snippet = snippet instanceof SnippetString ? snippet : new SnippetString(snippet);
  }

  static replace(range, snippet) {
    return new SnippetTextEdit(range, snippet);
  }

  static insert(position, snippet) {
    return new SnippetTextEdit(new Range(position, position), snippet);
  }
}

class WorkspaceEdit {
  constructor() {
    this._changes = new Map();
    this._fileOperations = [];
  }

  set(uri, edits) {
    const key = coerceUri(uri).toString();
    this._changes.set(key, (edits || []).slice());
  }

  get(uri) {
    const key = coerceUri(uri).toString();
    return this._changes.get(key) || [];
  }

  has(uri) {
    const key = coerceUri(uri).toString();
    return this._changes.has(key);
  }

  replace(uri, range, newText, metadata) {
    const edit = TextEdit.replace(range, newText);
    if (metadata !== undefined) edit.metadata = metadata;
    const edits = this.get(uri);
    edits.push(edit);
    this.set(uri, edits);
  }

  insert(uri, position, newText, metadata) {
    const edit = TextEdit.insert(position, newText);
    if (metadata !== undefined) edit.metadata = metadata;
    const edits = this.get(uri);
    edits.push(edit);
    this.set(uri, edits);
  }

  delete(uri, range, metadata) {
    const edit = TextEdit.delete(range);
    if (metadata !== undefined) edit.metadata = metadata;
    const edits = this.get(uri);
    edits.push(edit);
    this.set(uri, edits);
  }

  createFile(uri, options, metadata) {
    this._fileOperations.push({
      kind: 'create',
      uri: coerceUri(uri),
      options: options ? { ...options } : {},
      metadata,
    });
  }

  deleteFile(uri, options, metadata) {
    this._fileOperations.push({
      kind: 'delete',
      uri: coerceUri(uri),
      options: options ? { ...options } : {},
      metadata,
    });
  }

  renameFile(oldUri, newUri, options, metadata) {
    this._fileOperations.push({
      kind: 'rename',
      oldUri: coerceUri(oldUri),
      newUri: coerceUri(newUri),
      options: options ? { ...options } : {},
      metadata,
    });
  }

  entries() {
    return Array.from(this._changes.entries()).map(([k, edits]) => [Uri.parse(k), edits]);
  }

  get size() {
    let count = this._fileOperations.length;
    for (const edits of this._changes.values()) {
      count += edits.length;
    }
    return count;
  }

  toJSON() {
    const changes = {};
    for (const [uri, edits] of this._changes.entries()) {
      changes[uri] = edits;
    }
    if (this._fileOperations.length === 0) {
      return { changes };
    }
    const fileOperations = this._fileOperations.map((op) => {
      if (op.kind === 'rename') {
        return {
          kind: 'rename',
          oldUri: op.oldUri.toString(),
          newUri: op.newUri.toString(),
          options: op.options || {},
          ...(op.metadata ? { metadata: op.metadata } : {}),
        };
      }
      const opts = op.options ? { ...op.options } : {};
      if (opts.contents instanceof Uint8Array) {
        opts.contents = Array.from(opts.contents);
      }
      return {
        kind: op.kind,
        uri: op.uri.toString(),
        options: opts,
        ...(op.metadata ? { metadata: op.metadata } : {}),
      };
    });
    return { changes, documentChanges: fileOperations, fileOperations };
  }
}

class CodeActionKind {
  constructor(value) {
    this.value = String(value ?? '');
  }

  append(parts) {
    const suffix = String(parts ?? '');
    if (!suffix) {
      return this;
    }
    return new CodeActionKind(this.value ? `${this.value}.${suffix}` : suffix);
  }

  intersects(other) {
    if (!other) return false;
    const otherKind = other instanceof CodeActionKind ? other : new CodeActionKind(other);
    return this.contains(otherKind) || otherKind.contains(this);
  }

  contains(other) {
    if (!other) return false;
    const otherVal = other instanceof CodeActionKind ? other.value : String(other);
    if (this.value === otherVal) return true;
    if (this.value === '') return true;
    return otherVal.startsWith(`${this.value}.`);
  }

  toString() {
    return this.value;
  }

  valueOf() {
    return this.value;
  }

  toJSON() {
    return this.value;
  }
}

CodeActionKind.Empty = new CodeActionKind('');
CodeActionKind.QuickFix = new CodeActionKind('quickfix');
CodeActionKind.Refactor = new CodeActionKind('refactor');
CodeActionKind.RefactorExtract = CodeActionKind.Refactor.append('extract');
CodeActionKind.RefactorInline = CodeActionKind.Refactor.append('inline');
CodeActionKind.RefactorMove = CodeActionKind.Refactor.append('move');
CodeActionKind.RefactorRewrite = CodeActionKind.Refactor.append('rewrite');
CodeActionKind.Source = new CodeActionKind('source');
CodeActionKind.SourceOrganizeImports = CodeActionKind.Source.append('organizeImports');
CodeActionKind.SourceFixAll = CodeActionKind.Source.append('fixAll');
CodeActionKind.Notebook = new CodeActionKind('notebook');

const CodeActionTriggerKind = {
  Invoke: 1,
  Automatic: 2,
};

class CodeAction {
  constructor(title, kind) {
    this.title = title;
    this.kind = kind;
    this.diagnostics = [];
    this.isPreferred = false;
    this.disabled = undefined;
    this.edit = undefined;
    this.command = undefined;
  }
}

class EventEmitter {
  constructor(options) {
    this._options = options || {};
    this._listeners = [];
    this._disposed = false;
    this._event = null;
    this.fire = this.fire.bind(this);
    this.dispose = this.dispose.bind(this);
  }

  get event() {
    if (!this._event) {
      this._event = (listener, thisArgs, disposables) => {
        if (this._disposed) {
          return new Disposable(() => {});
        }
        if (this._listeners.length === 0 && typeof this._options.onWillAddFirstListener === 'function') {
          this._options.onWillAddFirstListener(this);
        }
        const fn =
          thisArgs !== undefined && thisArgs !== null ? listener.bind(thisArgs) : listener;
        const entry = { listener, fn, removed: false };
        this._listeners.push(entry);
        if (this._listeners.length === 1 && typeof this._options.onDidAddFirstListener === 'function') {
          this._options.onDidAddFirstListener(this);
        }

        const disposable = new Disposable(() => {
          if (entry.removed) return;
          entry.removed = true;
          const idx = this._listeners.indexOf(entry);
          if (idx !== -1) {
            this._listeners.splice(idx, 1);
            if (this._listeners.length === 0 && typeof this._options.onDidRemoveLastListener === 'function') {
              this._options.onDidRemoveLastListener(this);
            }
          }
        });

        if (Array.isArray(disposables)) {
          disposables.push(disposable);
        }
        return disposable;
      };
    }
    return this._event;
  }

  fire(data) {
    if (this._disposed) {
      return;
    }
    const snapshot = this._listeners.slice();
    for (const entry of snapshot) {
      if (this._disposed || entry.removed) {
        continue;
      }
      try {
        entry.fn(data);
      } catch (err) {
        console.error('[RustCode ExtHost] Error in EventEmitter listener:', err);
      }
    }
  }

  dispose() {
    if (this._disposed) {
      return;
    }
    this._disposed = true;
    for (const entry of this._listeners) {
      entry.removed = true;
    }
    this._listeners.length = 0;
    this._event = null;
  }
}

const TreeItemCollapsibleState = {
  None: 0,
  Collapsed: 1,
  Expanded: 2,
};

class TreeItem {
  constructor(labelOrResourceUri, collapsibleState = TreeItemCollapsibleState.None) {
    if (typeof labelOrResourceUri === 'string') {
      this.label = labelOrResourceUri;
    } else if (labelOrResourceUri && typeof labelOrResourceUri === 'object') {
      if (typeof labelOrResourceUri.label === 'string') {
        this.label = labelOrResourceUri.label;
      } else if (typeof labelOrResourceUri.path === 'string' || typeof labelOrResourceUri.fsPath === 'string') {
        this.resourceUri = labelOrResourceUri;
        const rawPath = labelOrResourceUri.fsPath || labelOrResourceUri.path || '';
        const trimmedPath = rawPath.replace(/[\\/]+$/, '');
        const parts = trimmedPath.split(/[\\/]/);
        this.label = parts[parts.length - 1] || rawPath;
      } else {
        this.label = String(labelOrResourceUri);
      }
    } else if (labelOrResourceUri === undefined || labelOrResourceUri === null) {
      this.label = undefined;
    } else {
      this.label = String(labelOrResourceUri);
    }
    this.id = undefined;
    this.description = undefined;
    this.tooltip = undefined;
    this.collapsibleState = collapsibleState;
    this.iconPath = undefined;
    this.contextValue = undefined;
    this.command = undefined;
    this.checkboxState = undefined;
    this.accessibilityInformation = undefined;
  }
}

const ConfigurationTarget = {
  Global: 1,
  Workspace: 2,
  WorkspaceFolder: 3,
};

const EndOfLine = {
  LF: 1,
  CRLF: 2,
};

const UIKind = {
  Desktop: 1,
  Web: 2,
};

const ViewColumn = {
  Active: -1,
  Beside: -2,
  One: 1,
  Two: 2,
  Three: 3,
  Four: 4,
  Five: 5,
  Six: 6,
  Seven: 7,
  Eight: 8,
  Nine: 9,
};

const TextEditorRevealType = {
  Default: 0,
  InCenter: 1,
  InCenterIfOutsideViewport: 2,
  AtTop: 3,
};

const TextEditorSelectionChangeKind = {
  Keyboard: 1,
  Mouse: 2,
  Command: 3,
};

const TextEditorCursorStyle = {
  Line: 1,
  Block: 2,
  Underline: 3,
  LineThin: 4,
  BlockOutline: 5,
  UnderlineThin: 6,
};

const TextEditorLineNumbersStyle = {
  Off: 0,
  On: 1,
  Relative: 2,
  Interval: 3,
};

const TextDocumentSaveReason = {
  Manual: 1,
  AfterDelay: 2,
  FocusOut: 3,
};

const TextDocumentChangeReason = {
  Undo: 1,
  Redo: 2,
};

const DecorationRangeBehavior = {
  OpenOpen: 0,
  ClosedClosed: 1,
  OpenClosed: 2,
  ClosedOpen: 3,
};

const OverviewRulerLane = {
  Left: 1,
  Center: 2,
  Right: 4,
  Full: 7,
};

const ProgressLocation = {
  SourceControl: 1,
  Window: 10,
  Notification: 15,
};

const QuickPickItemKind = {
  Separator: -1,
  Default: 0,
};

const QuickInputButtonLocation = {
  Title: 1,
  Inline: 2,
  Input: 3,
};

const QuickInputButtons = {
  Back: Object.freeze({
    iconPath: new ThemeIcon('arrow-left'),
    tooltip: 'Back',
  }),
};

const InputBoxValidationSeverity = {
  Info: 1,
  Warning: 2,
  Error: 3,
};

const ColorThemeKind = {
  Light: 1,
  Dark: 2,
  HighContrast: 3,
  HighContrastLight: 4,
};

const ExtensionMode = {
  Production: 1,
  Development: 2,
  Test: 3,
};

const ExtensionKind = {
  UI: 1,
  Workspace: 2,
};

const LanguageStatusSeverity = {
  Information: 0,
  Warning: 1,
  Error: 2,
};

const EnvironmentVariableMutatorType = {
  Replace: 1,
  Append: 2,
  Prepend: 3,
};

const IndentAction = {
  None: 0,
  Indent: 1,
  IndentOutdent: 2,
  Outdent: 3,
};

const SignatureHelpTriggerKind = {
  Invoke: 1,
  TriggerCharacter: 2,
  ContentChange: 3,
};

const TerminalExitReason = {
  Unknown: 0,
  Shutdown: 1,
  Process: 2,
  User: 3,
  Extension: 4,
};

const TerminalLocation = {
  Panel: 1,
  Editor: 2,
};

const FileType = {
  Unknown: 0,
  File: 1,
  Directory: 2,
  SymbolicLink: 64,
};

class FileSystemError extends Error {
  constructor(messageOrUri, code = 'Unknown') {
    const msg =
      messageOrUri && typeof messageOrUri === 'object' && typeof messageOrUri.toString === 'function'
        ? messageOrUri.toString()
        : String(messageOrUri || code);
    super(msg);
    this.name = 'FileSystemError';
    this.code = code;
  }

  static FileNotFound(messageOrUri) {
    return new FileSystemError(messageOrUri, 'FileNotFound');
  }

  static FileExists(messageOrUri) {
    return new FileSystemError(messageOrUri, 'FileExists');
  }

  static FileNotADirectory(messageOrUri) {
    return new FileSystemError(messageOrUri, 'FileNotADirectory');
  }

  static FileIsADirectory(messageOrUri) {
    return new FileSystemError(messageOrUri, 'FileIsADirectory');
  }

  static NoPermissions(messageOrUri) {
    return new FileSystemError(messageOrUri, 'NoPermissions');
  }

  static Unavailable(messageOrUri) {
    return new FileSystemError(messageOrUri, 'Unavailable');
  }
}

class RelativePattern {
  constructor(base, pattern) {
    if (base && typeof base === 'object' && base.uri) {
      this.baseUri = coerceUri(base.uri);
      this.base = this.baseUri.fsPath || this.baseUri.path || String(base.uri);
    } else if (base && typeof base === 'object' && (base.fsPath || base.path)) {
      this.baseUri = coerceUri(base);
      this.base = this.baseUri.fsPath || this.baseUri.path || String(base);
    } else {
      this.base = String(base || '');
      this.baseUri = Uri.file(this.base);
    }
    this.pattern = String(pattern || '');
  }

  toJSON() {
    return {
      base: this.base,
      baseUri: this.baseUri,
      pattern: this.pattern,
    };
  }
}

class MarkdownString {
  constructor(value = '', supportThemeIcons = false) {
    this.value = String(value || '');
    this.isTrusted = false;
    this.supportThemeIcons = Boolean(supportThemeIcons);
    this.supportHtml = false;
    this.baseUri = undefined;
  }

  appendText(value) {
    this.value += String(value || '');
    return this;
  }

  appendMarkdown(value) {
    this.value += String(value || '');
    return this;
  }

  appendCodeblock(value, language = '') {
    this.value += `\n\`\`\`${language || ''}\n${String(value || '')}\n\`\`\`\n`;
    return this;
  }
}

class Location {
  constructor(uri, rangeOrPosition) {
    this.uri = coerceUri(uri);
    if (rangeOrPosition instanceof Position) {
      this.range = new Range(rangeOrPosition, rangeOrPosition);
    } else if (rangeOrPosition && typeof rangeOrPosition === 'object' && rangeOrPosition.start && rangeOrPosition.end) {
      this.range = rangeOrPosition instanceof Range
        ? rangeOrPosition
        : new Range(rangeOrPosition.start, rangeOrPosition.end);
    } else if (rangeOrPosition && typeof rangeOrPosition === 'object' && typeof rangeOrPosition.line === 'number') {
      const p = toPositionObj(rangeOrPosition);
      this.range = new Range(p, p);
    } else {
      this.range = rangeOrPosition;
    }
  }

  toJSON() {
    return {
      uri: this.uri instanceof Uri ? this.uri.toString() : String(this.uri || ''),
      range: this.range,
    };
  }
}

class ParameterInformation {
  constructor(label, documentation) {
    this.label = label;
    this.documentation = documentation;
  }
}

class SignatureInformation {
  constructor(label, documentation) {
    this.label = label;
    this.documentation = documentation;
    this.parameters = [];
    this.activeParameter = undefined;
  }
}

class SignatureHelp {
  constructor() {
    this.signatures = [];
    this.activeSignature = 0;
    this.activeParameter = 0;
  }
}

class SemanticTokensLegend {
  constructor(tokenTypes = [], tokenModifiers = []) {
    this.tokenTypes = Array.isArray(tokenTypes) ? tokenTypes.slice() : [];
    this.tokenModifiers = Array.isArray(tokenModifiers) ? tokenModifiers.slice() : [];
  }
}

class SemanticTokens {
  constructor(data, resultId) {
    this.data = data instanceof Uint32Array ? Array.from(data) : Array.isArray(data) ? data.slice() : [];
    this.resultId = resultId;
  }
}

class SemanticTokensBuilder {
  constructor(legend) {
    this._legend = legend || new SemanticTokensLegend();
    this._data = [];
    this._prevLine = 0;
    this._prevChar = 0;
  }

  push(lineOrRange, charOrTokenType, lengthOrModifiers, tokenTypeOrUndefined, tokenModifiers) {
    let line;
    let char;
    let length;
    let tokenTypeIdx = 0;
    let modBits = 0;

    if (typeof lineOrRange === 'number') {
      line = lineOrRange;
      char = charOrTokenType;
      length = lengthOrModifiers;
      tokenTypeIdx = typeof tokenTypeOrUndefined === 'number'
        ? tokenTypeOrUndefined
        : Math.max(0, this._legend.tokenTypes.indexOf(tokenTypeOrUndefined));
      if (Array.isArray(tokenModifiers)) {
        for (const m of tokenModifiers) {
          const idx = this._legend.tokenModifiers.indexOf(m);
          if (idx >= 0 && idx < 32) modBits |= (1 << idx);
        }
      } else if (typeof tokenModifiers === 'number') {
        modBits = tokenModifiers;
      }
    } else if (lineOrRange && lineOrRange.start && lineOrRange.end) {
      line = lineOrRange.start.line;
      char = lineOrRange.start.character;
      length = Math.max(0, lineOrRange.end.character - lineOrRange.start.character);
      tokenTypeIdx = Math.max(0, this._legend.tokenTypes.indexOf(charOrTokenType));
      if (Array.isArray(lengthOrModifiers)) {
        for (const m of lengthOrModifiers) {
          const idx = this._legend.tokenModifiers.indexOf(m);
          if (idx >= 0 && idx < 32) modBits |= (1 << idx);
        }
      }
    } else {
      return;
    }

    const deltaLine = line - this._prevLine;
    const deltaChar = deltaLine === 0 ? (char - this._prevChar) : char;
    this._data.push(deltaLine, deltaChar, length, tokenTypeIdx, modBits);
    this._prevLine = line;
    this._prevChar = char;
  }

  build(resultId) {
    return new SemanticTokens(this._data, resultId);
  }
}

const InlayHintKind = {
  Type: 1,
  Parameter: 2,
};

class InlayHintLabelPart {
  constructor(value) {
    this.value = String(value || '');
    this.tooltip = undefined;
    this.location = undefined;
    this.command = undefined;
  }
}

class InlayHint {
  constructor(position, label, kind) {
    this.position = position;
    this.label = label;
    this.kind = kind;
    this.paddingLeft = false;
    this.paddingRight = false;
    this.tooltip = undefined;
    this.textEdits = undefined;
  }
}

class CodeLens {
  constructor(range, command) {
    this.range = range;
    this.command = command;
  }

  get isResolved() {
    return Boolean(this.command);
  }
}

class DocumentLink {
  constructor(range, target) {
    this.range = range;
    this.target = target !== undefined && target !== null ? coerceUri(target) : undefined;
    this.tooltip = undefined;
  }

  toJSON() {
    return {
      range: this.range,
      target: this.target instanceof Uri ? this.target.toString() : this.target,
      tooltip: this.tooltip,
    };
  }
}

const SymbolKind = {
  File: 0,
  Module: 1,
  Namespace: 2,
  Package: 3,
  Class: 4,
  Method: 5,
  Property: 6,
  Field: 7,
  Constructor: 8,
  Enum: 9,
  Interface: 10,
  Function: 11,
  Variable: 12,
  Constant: 13,
  String: 14,
  Number: 15,
  Boolean: 16,
  Array: 17,
  Object: 18,
  Key: 19,
  Null: 20,
  EnumMember: 21,
  Struct: 22,
  Event: 23,
  Operator: 24,
  TypeParameter: 25,
};

const SymbolTag = {
  Deprecated: 1,
};

class DocumentSymbol {
  constructor(name, detail, kind, range, selectionRange) {
    this.name = String(name ?? '');
    this.detail = detail !== undefined && detail !== null ? String(detail) : '';
    this.kind = kind;
    this.tags = [];
    this.range = range;
    this.selectionRange = selectionRange || range;
    this.children = [];
  }
}

class SymbolInformation {
  constructor(name, kind, containerNameOrRange, locationOrUri, containerName) {
    this.name = String(name ?? '');
    this.kind = kind;
    this.tags = [];
    if (
      containerNameOrRange instanceof Range ||
      (containerNameOrRange && typeof containerNameOrRange === 'object' && containerNameOrRange.start && containerNameOrRange.end)
    ) {
      this.location = new Location(locationOrUri, containerNameOrRange);
      this.containerName = containerName !== undefined ? String(containerName) : '';
    } else {
      this.containerName = containerNameOrRange !== undefined && containerNameOrRange !== null
        ? String(containerNameOrRange)
        : '';
      this.location = locationOrUri instanceof Location
        ? locationOrUri
        : (locationOrUri && locationOrUri.uri ? new Location(locationOrUri.uri, locationOrUri.range) : locationOrUri);
    }
  }

  toJSON() {
    return {
      name: this.name,
      kind: this.kind,
      tags: this.tags,
      containerName: this.containerName,
      location: this.location && typeof this.location.toJSON === 'function'
        ? this.location.toJSON()
        : this.location,
    };
  }
}

class Color {
  constructor(red, green, blue, alpha) {
    this.red = Number(red);
    this.green = Number(green);
    this.blue = Number(blue);
    this.alpha = Number(alpha);
  }
}

class ColorInformation {
  constructor(range, color) {
    this.range = range;
    this.color = color;
  }
}

class ColorPresentation {
  constructor(label) {
    this.label = String(label ?? '');
    this.textEdit = undefined;
    this.additionalTextEdits = undefined;
  }
}

const FoldingRangeKind = {
  Comment: 1,
  Imports: 2,
  Region: 3,
};

class FoldingRange {
  constructor(start, end, kind) {
    this.start = start;
    this.end = end;
    this.kind = kind;
  }
}

class SelectionRange {
  constructor(range, parent) {
    this.range = range;
    this.parent = parent;
  }
}

const DocumentHighlightKind = {
  Text: 0,
  Read: 1,
  Write: 2,
};

class DocumentHighlight {
  constructor(range, kind = DocumentHighlightKind.Text) {
    this.range = range;
    this.kind = kind;
  }
}

class LinkedEditingRanges {
  constructor(ranges, wordPattern) {
    this.ranges = Array.isArray(ranges) ? ranges : [];
    this.wordPattern = wordPattern;
  }
}

class EvaluatableExpression {
  constructor(range, expression) {
    this.range = range;
    this.expression = expression;
  }
}

class InlineValueText {
  constructor(range, text) {
    this.range = range;
    this.text = String(text ?? '');
  }
}

class InlineValueVariableLookup {
  constructor(range, variableName, caseSensitiveLookup = true) {
    this.range = range;
    this.variableName = variableName;
    this.caseSensitiveLookup = Boolean(caseSensitiveLookup);
  }
}

class InlineValueEvaluatableExpression {
  constructor(range, expression) {
    this.range = range;
    this.expression = expression;
  }
}

class DocumentDropOrPasteEditKind {
  constructor(value) {
    this.value = String(value ?? '');
  }

  append(...parts) {
    const joined = [this.value, ...parts].filter(Boolean).join('.');
    return new DocumentDropOrPasteEditKind(joined);
  }

  intersects(other) {
    return this.contains(other) || (other && typeof other.contains === 'function' && other.contains(this));
  }

  contains(other) {
    const otherVal = other && typeof other.value === 'string' ? other.value : String(other ?? '');
    return this.value === otherVal || otherVal.startsWith(this.value + '.') || this.value === '';
  }
}

DocumentDropOrPasteEditKind.Empty = new DocumentDropOrPasteEditKind('');
DocumentDropOrPasteEditKind.Text = new DocumentDropOrPasteEditKind('text');
DocumentDropOrPasteEditKind.TextPlain = new DocumentDropOrPasteEditKind('text.plain');

class DocumentDropEdit {
  constructor(insertText, title, kind) {
    this.insertText = insertText;
    this.title = title;
    this.kind = kind;
    this.additionalEdit = undefined;
    this.yieldTo = undefined;
  }
}

class DocumentPasteEdit {
  constructor(insertText, title, kind) {
    this.insertText = insertText;
    this.title = title;
    this.kind = kind;
    this.additionalEdit = undefined;
    this.yieldTo = undefined;
  }
}

class CallHierarchyItem {
  constructor(kind, name, detail, uri, range, selectionRange) {
    this.kind = kind;
    this.name = name;
    this.detail = detail;
    this.uri = coerceUri(uri);
    this.range = range;
    this.selectionRange = selectionRange;
    this.tags = undefined;
  }

  toJSON() {
    return {
      kind: this.kind,
      name: this.name,
      detail: this.detail,
      uri: this.uri instanceof Uri ? this.uri.toString() : String(this.uri || ''),
      range: this.range,
      selectionRange: this.selectionRange,
      ...(this.tags ? { tags: this.tags } : {}),
    };
  }
}

class CallHierarchyIncomingCall {
  constructor(from, fromRanges) {
    this.from = from;
    this.fromRanges = fromRanges || [];
  }
}

class CallHierarchyOutgoingCall {
  constructor(to, fromRanges) {
    this.to = to;
    this.fromRanges = fromRanges || [];
  }
}

class TypeHierarchyItem {
  constructor(kind, name, detail, uri, range, selectionRange) {
    this.kind = kind;
    this.name = name;
    this.detail = detail;
    this.uri = coerceUri(uri);
    this.range = range;
    this.selectionRange = selectionRange;
    this.tags = undefined;
  }

  toJSON() {
    return {
      kind: this.kind,
      name: this.name,
      detail: this.detail,
      uri: this.uri instanceof Uri ? this.uri.toString() : String(this.uri || ''),
      range: this.range,
      selectionRange: this.selectionRange,
      ...(this.tags ? { tags: this.tags } : {}),
    };
  }
}

class TabInputText {
  constructor(uri) {
    this.uri = coerceUri(uri);
  }
}

class TabInputTextDiff {
  constructor(original, modified) {
    this.original = coerceUri(original);
    this.modified = coerceUri(modified);
  }
}

class TabInputCustom {
  constructor(uri, viewType) {
    this.uri = coerceUri(uri);
    this.viewType = String(viewType ?? '');
  }
}

class TabInputWebview {
  constructor(viewType) {
    this.viewType = String(viewType ?? '');
  }
}

class TabInputNotebook {
  constructor(uri, notebookType) {
    this.uri = coerceUri(uri);
    this.notebookType = String(notebookType ?? '');
  }
}

class TabInputNotebookDiff {
  constructor(original, modified, notebookType) {
    this.original = coerceUri(original);
    this.modified = coerceUri(modified);
    this.notebookType = String(notebookType ?? '');
  }
}

class TabInputTerminal {
  constructor() {}
}

class FileDecoration {
  constructor(badge, tooltip, color) {
    this.badge = badge;
    this.tooltip = tooltip;
    this.color = color;
    this.propagate = undefined;
  }
}

class TerminalLink {
  constructor(startIndex, length, tooltip) {
    this.startIndex = startIndex;
    this.length = length;
    this.tooltip = tooltip;
  }
}

class TerminalProfile {
  constructor(options) {
    this.options = options;
  }
}

const LogLevel = {
  Off: 0,
  Trace: 1,
  Debug: 2,
  Info: 3,
  Warning: 4,
  Error: 5,
};

const FileChangeType = {
  Changed: 1,
  Created: 2,
  Deleted: 3,
};

const TreeItemCheckboxState = {
  Unchecked: 0,
  Checked: 1,
};

class DataTransferItem {
  constructor(value) {
    this.value = value;
  }

  asString() {
    if (typeof this.value === 'string') {
      return Promise.resolve(this.value);
    }
    if (this.value instanceof Uint8Array || (typeof Buffer !== 'undefined' && Buffer.isBuffer(this.value))) {
      return Promise.resolve(Buffer.from(this.value).toString('utf8'));
    }
    return Promise.resolve(JSON.stringify(this.value ?? ''));
  }

  asFile() {
    return this.value && typeof this.value === 'object' && this.value.name ? this.value : undefined;
  }
}

class DataTransfer {
  constructor(initialEntries = []) {
    this._map = new Map();
    if (Array.isArray(initialEntries)) {
      for (const [mime, val] of initialEntries) {
        this.set(mime, val instanceof DataTransferItem ? val : new DataTransferItem(val));
      }
    } else if (initialEntries && typeof initialEntries === 'object') {
      for (const [mime, val] of Object.entries(initialEntries)) {
        this.set(mime, val instanceof DataTransferItem ? val : new DataTransferItem(val));
      }
    }
  }

  get(mimeType) {
    return this._map.get(mimeType);
  }

  set(mimeType, value) {
    this._map.set(mimeType, value instanceof DataTransferItem ? value : new DataTransferItem(value));
  }

  forEach(cb, thisArg) {
    for (const [mime, item] of this._map.entries()) {
      cb.call(thisArg, item, mime, this);
    }
  }

  [Symbol.iterator]() {
    return this._map.entries();
  }

  toJSON() {
    const out = {};
    for (const [mime, item] of this._map.entries()) {
      out[mime] = item && item.value !== undefined ? item.value : null;
    }
    return out;
  }
}

module.exports = {
  Position,
  Range,
  Selection,
  Uri,
  Disposable,
  CancellationError,
  CancellationTokenSource,
  CancellationToken,
  EventEmitter,
  DiagnosticSeverity,
  DiagnosticTag,
  DiagnosticRelatedInformation,
  Diagnostic,
  CompletionItemKind,
  CompletionItemTag,
  CompletionTriggerKind,
  CompletionItem,
  CompletionList,
  Hover,
  StatusBarAlignment,
  ThemeColor,
  ThemeIcon,
  SnippetString,
  TextEdit,
  SnippetTextEdit,
  WorkspaceEdit,
  CodeActionKind,
  CodeActionTriggerKind,
  CodeAction,
  TreeItemCollapsibleState,
  TreeItem,
  ConfigurationTarget,
  EndOfLine,
  UIKind,
  ViewColumn,
  TextEditorRevealType,
  TextEditorSelectionChangeKind,
  TextEditorCursorStyle,
  TextEditorLineNumbersStyle,
  TextDocumentSaveReason,
  TextDocumentChangeReason,
  DecorationRangeBehavior,
  OverviewRulerLane,
  ProgressLocation,
  QuickPickItemKind,
  QuickInputButtonLocation,
  QuickInputButtons,
  InputBoxValidationSeverity,
  ColorThemeKind,
  ExtensionMode,
  ExtensionKind,
  LanguageStatusSeverity,
  EnvironmentVariableMutatorType,
  IndentAction,
  SignatureHelpTriggerKind,
  TerminalExitReason,
  TerminalLocation,
  FileType,
  FileSystemError,
  RelativePattern,
  MarkdownString,
  Location,
  ParameterInformation,
  SignatureInformation,
  SignatureHelp,
  SemanticTokensLegend,
  SemanticTokens,
  SemanticTokensBuilder,
  InlayHintKind,
  InlayHintLabelPart,
  InlayHint,
  CodeLens,
  DocumentLink,
  SymbolKind,
  SymbolTag,
  DocumentSymbol,
  SymbolInformation,
  Color,
  ColorInformation,
  ColorPresentation,
  FoldingRangeKind,
  FoldingRange,
  SelectionRange,
  DocumentHighlightKind,
  DocumentHighlight,
  LinkedEditingRanges,
  EvaluatableExpression,
  InlineValueText,
  InlineValueVariableLookup,
  InlineValueEvaluatableExpression,
  DocumentDropOrPasteEditKind,
  DocumentDropEdit,
  DocumentPasteEdit,
  CallHierarchyItem,
  CallHierarchyIncomingCall,
  CallHierarchyOutgoingCall,
  TypeHierarchyItem,
  TabInputText,
  TabInputTextDiff,
  TabInputCustom,
  TabInputWebview,
  TabInputNotebook,
  TabInputNotebookDiff,
  TabInputTerminal,
  FileDecoration,
  TerminalLink,
  TerminalProfile,
  LogLevel,
  FileChangeType,
  TreeItemCheckboxState,
  DataTransferItem,
  DataTransfer,
};
