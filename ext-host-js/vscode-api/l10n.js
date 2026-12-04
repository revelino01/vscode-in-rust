// vscode.l10n — extension string localization.
//
// Bundles follow VS Code's `l10n/bundle.l10n.<locale>.json` format: a flat object
// mapping the English message (or `message/comment` key) to its translation.
// RustCode passes the active bundle path in RUSTCODE_L10N_BUNDLE; extensions and
// tests can also install one with `l10n._setBundle()`.

'use strict';

const fs = require('fs');
const path = require('path');
const rpc = require('../rpc-bridge');
const { Uri } = require('./types');

let bundle;
let bundleUri;

function coerceUriValue(uri) {
  if (!uri) {
    return undefined;
  }
  if (uri instanceof Uri) {
    return uri;
  }
  if (typeof uri === 'string') {
    return uri.indexOf('://') !== -1 ? Uri.parse(uri) : Uri.file(path.resolve(uri));
  }
  if (typeof uri === 'object') {
    if (typeof uri.scheme === 'string' && typeof uri.path === 'string') {
      return Uri.from(uri);
    }
    if (typeof uri.fsPath === 'string') {
      return Uri.file(uri.fsPath);
    }
  }
  return undefined;
}

function loadBundleFromFile(file) {
  if (!file || typeof file !== 'string') {
    bundle = undefined;
    bundleUri = undefined;
    return undefined;
  }
  try {
    const resolved = path.resolve(file);
    const parsed = JSON.parse(fs.readFileSync(resolved, 'utf8'));
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      bundle = parsed;
      bundleUri = Uri.file(resolved);
      return bundle;
    }
    bundle = undefined;
    bundleUri = undefined;
    return undefined;
  } catch (_err) {
    bundle = undefined;
    bundleUri = undefined;
    return undefined;
  }
}

function loadBundleFromEnv() {
  const file = typeof process !== 'undefined' && process.env ? process.env.RUSTCODE_L10N_BUNDLE : undefined;
  return loadBundleFromFile(file);
}

loadBundleFromEnv();

function format(template, args) {
  if (args === undefined || args === null) {
    return template;
  }
  return template.replace(new RegExp('\\{([^{}]+)\\}', 'g'), (match, key) => {
    if (Array.isArray(args)) {
      const idx = Number(key);
      return Number.isInteger(idx) && idx >= 0 && idx < args.length ? String(args[idx]) : match;
    }
    if (typeof args === 'object') {
      return Object.prototype.hasOwnProperty.call(args, key) ? String(args[key]) : match;
    }
    return match;
  });
}

function extractTranslation(entry) {
  if (typeof entry === 'string') {
    return entry;
  }
  if (entry && typeof entry === 'object' && typeof entry.message === 'string') {
    return entry.message;
  }
  return undefined;
}

function lookup(message, comment) {
  if (!bundle) {
    return undefined;
  }
  if (comment) {
    if (Array.isArray(comment)) {
      const joinedNewline = `${message}/${comment.join('\n')}`;
      if (Object.prototype.hasOwnProperty.call(bundle, joinedNewline)) {
        const res = extractTranslation(bundle[joinedNewline]);
        if (res !== undefined) return res;
      }
      const joinedFlat = `${message}/${comment.join('')}`;
      if (Object.prototype.hasOwnProperty.call(bundle, joinedFlat)) {
        const res = extractTranslation(bundle[joinedFlat]);
        if (res !== undefined) return res;
      }
    } else {
      const key = `${message}/${String(comment)}`;
      if (Object.prototype.hasOwnProperty.call(bundle, key)) {
        const res = extractTranslation(bundle[key]);
        if (res !== undefined) return res;
      }
    }
  }
  if (Object.prototype.hasOwnProperty.call(bundle, message)) {
    return extractTranslation(bundle[message]);
  }
  return undefined;
}

const l10n = {
  /**
   * t(message, ...args) | t(message, { named }) | t({ message, args, comment })
   */
  t(first, ...rest) {
    if (first && typeof first === 'object') {
      const message = String(first.message !== undefined && first.message !== null ? first.message : '');
      const translated = lookup(message, first.comment);
      return format(translated !== undefined ? translated : message, first.args);
    }
    const message = String(first !== undefined && first !== null ? first : '');
    const translated = lookup(message);
    const tpl = translated !== undefined ? translated : message;
    if (rest.length === 1 && rest[0] && typeof rest[0] === 'object' && !Array.isArray(rest[0])) {
      return format(tpl, rest[0]);
    }
    if (rest.length === 0) {
      return tpl;
    }
    return format(tpl, rest);
  },

  get bundle() {
    return bundle;
  },

  get uri() {
    return bundleUri;
  },

  _setBundle(contents, uri) {
    bundle = contents && typeof contents === 'object' && !Array.isArray(contents) ? contents : undefined;
    bundleUri = bundle ? coerceUriValue(uri) : undefined;
  },

  _reloadFromEnv() {
    return loadBundleFromEnv();
  },
};

rpc.createEvent('l10n.onDidChangeBundle')((payload) => {
  if (!payload || typeof payload !== 'object') {
    return;
  }
  if (typeof payload.path === 'string' && payload.path) {
    loadBundleFromFile(payload.path);
  } else if (payload.bundle && typeof payload.bundle === 'object') {
    l10n._setBundle(payload.bundle, payload.uri);
  }
});

module.exports = { l10n };
