// vscode.l10n — extension string localization (Phase 11 M3).
//
// Bundles follow VS Code's `l10n/bundle.l10n.<locale>.json` format: a flat object
// mapping the English message (or `message/comment` key) to its translation.
// RustCode passes the active bundle path in RUSTCODE_L10N_BUNDLE; extensions and
// tests can also install one with `l10n._setBundle()`.

'use strict';

const fs = require('fs');
const path = require('path');

let bundle;
let bundleUri;

function loadBundleFromEnv() {
  const file = typeof process !== 'undefined' && process.env ? process.env.RUSTCODE_L10N_BUNDLE : undefined;
  if (!file) {
    return undefined;
  }
  try {
    const parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
    bundleUri = { scheme: 'file', fsPath: path.resolve(file), path: path.resolve(file).replace(/\\/g, '/') };
    return parsed && typeof parsed === 'object' ? parsed : undefined;
  } catch (_err) {
    return undefined;
  }
}

bundle = loadBundleFromEnv();

function format(template, args) {
  if (!args) {
    return template;
  }
  return template.replace(/\{([^{}]+)\}/g, (match, key) => {
    if (Array.isArray(args)) {
      const idx = Number(key);
      return Number.isInteger(idx) && idx >= 0 && idx < args.length ? String(args[idx]) : match;
    }
    return Object.prototype.hasOwnProperty.call(args, key) ? String(args[key]) : match;
  });
}

function lookup(message, comment) {
  if (!bundle) {
    return undefined;
  }
  if (comment) {
    const commented = bundle[`${message}/${Array.isArray(comment) ? comment.join('') : comment}`];
    if (commented !== undefined) {
      return typeof commented === 'string' ? commented : commented.message;
    }
  }
  const entry = bundle[message];
  if (entry === undefined) {
    return undefined;
  }
  return typeof entry === 'string' ? entry : entry && entry.message;
}

const l10n = {
  /**
   * t(message, ...args) | t(message, { named }) | t({ message, args, comment })
   */
  t(first, ...rest) {
    if (first && typeof first === 'object') {
      const message = String(first.message || '');
      const translated = lookup(message, first.comment) || message;
      return format(translated, first.args);
    }
    const message = String(first === undefined ? '' : first);
    const translated = lookup(message) || message;
    if (rest.length === 1 && rest[0] && typeof rest[0] === 'object' && !Array.isArray(rest[0])) {
      return format(translated, rest[0]);
    }
    return format(translated, rest);
  },

  get bundle() {
    return bundle;
  },

  get uri() {
    return bundleUri;
  },

  _setBundle(contents, uri) {
    bundle = contents && typeof contents === 'object' ? contents : undefined;
    bundleUri = uri;
  },
};

module.exports = { l10n };
