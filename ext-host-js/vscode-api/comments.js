// vscode.comments API implementation

const rpc = require('../rpc-bridge');
const { Uri, Range, Position } = require('./types');

const CommentThreadCollapsibleState = {
  Collapsed: 0,
  Expanded: 1,
};

const CommentMode = {
  Editing: 0,
  Preview: 1,
};

const CommentThreadState = {
  Unresolved: 0,
  Resolved: 1,
};

let nextThreadId = 1;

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

function serializeComment(c) {
  if (!c || typeof c !== 'object') return c;
  const body = c.body && typeof c.body === 'object' && typeof c.body.value === 'string'
    ? { value: c.body.value, isTrusted: Boolean(c.body.isTrusted) }
    : String(c.body ?? '');
  return {
    body,
    mode: typeof c.mode === 'number' ? c.mode : CommentMode.Preview,
    author: c.author
      ? {
          name: String(c.author.name ?? ''),
          iconPath: c.author.iconPath && typeof c.author.iconPath.toString === 'function'
            ? c.author.iconPath.toString()
            : c.author.iconPath,
        }
      : { name: '' },
    contextValue: c.contextValue,
    label: c.label,
    reactions: Array.isArray(c.reactions) ? c.reactions : undefined,
    timestamp: c.timestamp instanceof Date ? c.timestamp.toISOString() : c.timestamp,
  };
}

class CommentReply {
  constructor(text, thread) {
    this.text = String(text ?? '');
    this.thread = thread;
  }
}

class CommentThread {
  constructor(controllerId, uri, range, comments = [], onDispose = null) {
    this._id = `comment_thread_${nextThreadId++}`;
    this._controllerId = controllerId;
    this.uri = toUriObject(uri);
    this._range = range instanceof Range
      ? range
      : (range && range.start && range.end
          ? new Range(
              new Position(range.start.line || 0, range.start.character || 0),
              new Position(range.end.line || 0, range.end.character || 0)
            )
          : undefined);
    this._comments = Array.isArray(comments) ? comments.slice() : [];
    this._collapsibleState = CommentThreadCollapsibleState.Collapsed;
    this._canReply = true;
    this._contextValue = undefined;
    this._label = undefined;
    this._state = CommentThreadState.Unresolved;
    this._disposed = false;
    this._onDispose = onDispose;

    rpc.fireAndForget('comments.createCommentThread', this._serialize());
  }

  _serialize() {
    return {
      id: this._id,
      controllerId: this._controllerId,
      uri: this.uri.toString(),
      range: this._range,
      comments: this._comments.map(serializeComment),
      collapsibleState: this._collapsibleState,
      canReply: this._canReply,
      contextValue: this._contextValue,
      label: this._label,
      state: this._state,
    };
  }

  _sync() {
    if (this._disposed) return;
    rpc.fireAndForget('comments.updateCommentThread', this._serialize());
  }

  get range() { return this._range; }
  set range(v) { this._range = v; this._sync(); }

  get comments() { return this._comments; }
  set comments(v) { this._comments = Array.isArray(v) ? v.slice() : []; this._sync(); }

  get collapsibleState() { return this._collapsibleState; }
  set collapsibleState(v) { this._collapsibleState = v; this._sync(); }

  get canReply() { return this._canReply; }
  set canReply(v) { this._canReply = Boolean(v); this._sync(); }

  get contextValue() { return this._contextValue; }
  set contextValue(v) { this._contextValue = v; this._sync(); }

  get label() { return this._label; }
  set label(v) { this._label = v; this._sync(); }

  get state() { return this._state; }
  set state(v) { this._state = v; this._sync(); }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    if (typeof this._onDispose === 'function') {
      this._onDispose();
      this._onDispose = null;
    }
    rpc.fireAndForget('comments.disposeCommentThread', {
      id: this._id,
      controllerId: this._controllerId,
    });
  }
}

class CommentController {
  constructor(id, label) {
    this.id = String(id || '');
    this.label = String(label || '');
    this._options = undefined;
    this._commentingRangeProvider = undefined;
    this._reactionHandler = undefined;
    this._threads = new Map();
    this._disposed = false;
    this._onDispose = null;
  }

  _syncMeta() {
    if (this._disposed) return;
    rpc.fireAndForget('comments.updateCommentController', {
      id: this.id,
      label: this.label,
      options: this._options,
      hasCommentingRangeProvider: Boolean(this._commentingRangeProvider),
      hasReactionHandler: Boolean(this._reactionHandler),
    });
  }

  get options() { return this._options; }
  set options(v) { this._options = v; this._syncMeta(); }

  get commentingRangeProvider() { return this._commentingRangeProvider; }
  set commentingRangeProvider(v) { this._commentingRangeProvider = v; this._syncMeta(); }

  get reactionHandler() { return this._reactionHandler; }
  set reactionHandler(v) { this._reactionHandler = v; this._syncMeta(); }

  createCommentThread(uri, range, comments = []) {
    if (this._disposed) {
      throw new Error(`CommentController '${this.id}' is disposed`);
    }
    const thread = new CommentThread(this.id, uri, range, comments, () => {
      this._threads.delete(thread._id);
    });
    this._threads.set(thread._id, thread);
    return thread;
  }

  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    for (const thread of Array.from(this._threads.values())) {
      thread.dispose();
    }
    this._threads.clear();
    if (typeof this._onDispose === 'function') {
      this._onDispose();
      this._onDispose = null;
    }
    rpc.fireAndForget('comments.disposeCommentController', { id: this.id });
  }
}

const comments = {
  createCommentController(id, label) {
    const controller = new CommentController(id, label);
    const proxyDisp = rpc.registerObjectProxy(
      'CommentController',
      controller.id,
      {
        provideCommentingRanges: (document, token) => {
          if (
            controller.commentingRangeProvider &&
            typeof controller.commentingRangeProvider.provideCommentingRanges === 'function'
          ) {
            return controller.commentingRangeProvider.provideCommentingRanges(document, token);
          }
          return [];
        },
        reactionHandler: (comment, reaction) => {
          if (typeof controller.reactionHandler === 'function') {
            return controller.reactionHandler(comment, reaction);
          }
          return undefined;
        },
      },
      ['provideCommentingRanges', 'reactionHandler'],
      { selector: controller.id, id: controller.id, label: controller.label }
    );

    rpc.fireAndForget('comments.createCommentController', {
      id: controller.id,
      label: controller.label,
    });

    controller._onDispose = () => {
      proxyDisp.dispose();
    };
    return controller;
  },
};

module.exports = {
  comments,
  CommentThreadCollapsibleState,
  CommentMode,
  CommentThreadState,
  CommentThread,
  CommentReply,
  CommentController,
};
